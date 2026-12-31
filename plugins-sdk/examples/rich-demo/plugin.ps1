# rich-demo —— MLand v0.25.0 原生功能区「富组件」示例（Plugin API v3）
# view.components 支持：button / input / chart / link；旧 rows 仍可混排。
# 交互：按钮/Link/输入提交 → 宿主给插件发 {"type":"command","id":...,"values":{输入id:值}}。
# 本示例故意**只在 activate/command 后发 view**（启动时不发）：用于验证 view 持久化 ——
# 宿主重启/重扫后，即使插件不再重发，也会恢复最后一次 view（含输入框值）。
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
[Console]::InputEncoding = New-Object System.Text.UTF8Encoding($false)

function Send-Json($obj) {
    [Console]::Out.WriteLine(($obj | ConvertTo-Json -Compress -Depth 8))
    [Console]::Out.Flush()
}

$script:base = @(3, 5, 2, 6, 4, 7, 5)
$script:note = ''
$script:title = '尚未加载'
$script:detail = '点开顶部插件槽（activate）加载原生页'

function Send-View {
    $chartVals = @($script:base | ForEach-Object { $_ })
    $noteValue = $script:note
    Send-Json @{
        type = 'view'
        title = '富组件演示'
        components = @(
            @{
                type = 'chart'; id = 'week'; title = '近 7 天'; kind = 'bar'; unit = '次'
                labels = @('一', '二', '三', '四', '五', '六', '日')
                values = $chartVals
            },
            @{
                type = 'input'; id = 'note'; label = '备注'
                value = $noteValue; placeholder = '写点什么，然后按「保存备注」'
                maxLength = 40; command = 'apply'
            },
            @{ type = 'button'; id = 'refresh'; label = '刷新图表（+1）'; command = 'refresh'; style = 'primary' },
            @{
                type = 'button'; id = 'apply'; label = '保存备注'; title = '应用备注'
                detail = '把输入内容随 command 交给插件（values.note）'; command = 'apply'; style = 'secondary'
            },
            @{
                type = 'link'; id = 'docs'; label = '打开示例链接'; title = '链接组件'
                detail = '点击用系统默认浏览器打开（代替内嵌网页）'; url = 'https://example.com/'
            }
        )
        rows = @(
            @{
                app = '旧式行'; title = '旧式 rows 仍兼容'
                detail = '与富组件混排；点行发 command=refresh'; command = 'refresh'; badge = '运行'
            }
        )
    }
}

function Update-Status([string]$text) {
    $script:title = $text
    Send-Json @{ type = 'status'; text = ("富组件演示 · " + $text) }
}

Send-Json @{ type = 'status'; text = '已就绪（点开槽位加载原生页 / 持久化演示）' }

while ($true) {
    $line = [Console]::In.ReadLine()
    if ($null -eq $line) { break }
    if ($line.Trim().Length -eq 0) { continue }
    try { $msg = $line | ConvertFrom-Json } catch { continue }

    if ($msg.type -eq 'activate') {
        # v0.25.0：activate 带当前输入框 values（重启后回填，再回 view 不会清空恢复的输入值）。
        if ($null -ne $msg.values -and $null -ne $msg.values.note) { $script:note = [string]$msg.values.note }
        Send-View
        Update-Status '已加载'
    }
    elseif ($msg.type -eq 'command' -and $msg.id -eq 'refresh') {
        for ($i = 0; $i -lt $script:base.Count; $i++) {
            $script:base[$i] = (($script:base[$i] + 1) % 9)
        }
        Send-View
        Update-Status '图表已刷新（+1）'
    }
    elseif ($msg.type -eq 'command' -and $msg.id -eq 'apply') {
        $note = ''
        if ($null -ne $msg.values -and $null -ne $msg.values.note) { $note = [string]$msg.values.note }
        $script:note = $note
        Send-View
        Update-Status ('已保存备注：' + $script:note)
        if ($script:note.Length -gt 0) {
            Send-Json @{ type = 'notify'; title = '富组件演示'; body = ('备注已保存：' + $script:note); app = '富组件演示' }
        }
    }
    elseif ($msg.type -eq 'stop') {
        break
    }
}
