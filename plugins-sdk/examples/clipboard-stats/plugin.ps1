# clipboard-stats —— MLand 示例插件（API v4 / v0.26.0 起：剪贴板增强插件）
# 清单写 "enhances": "clipboard" → 不占独立功能区 tab；view 合并进「剪贴板」页最前（区段头「剪贴板统计 · 扩展」+ 行）。
# 点开剪贴板页 / 再次点击剪贴板 tab：host 发 activate → 本插件读取剪贴板 → 回 view（统计行）；
# 点统计行（command stats）或插件中心命令 → 重新统计。演示：enhances / activate / view / command / status / 系统剪贴板。
# 旧版 v1.2.0（"slot": true）也会被宿主兼容识别为剪贴板增强；v1.3.0 起改为显式 enhances，且不再重复发通知。

[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
[Console]::InputEncoding = New-Object System.Text.UTF8Encoding($false)
Add-Type -AssemblyName System.Windows.Forms

function Send-Json($obj) {
    [Console]::Out.WriteLine(($obj | ConvertTo-Json -Compress -Depth 8))
    [Console]::Out.Flush()
}

$script:lastTitle = '尚未统计'
$script:lastDetail = '点本行读取当前剪贴板'
$script:lastBody = '剪贴板里没有文本（或只有文件/图片）。'

function Send-View {
    # 剪贴板增强：宿主自动加区段头（剪贴板统计 · 扩展）；这里只提供 1 行可点的统计行。
    Send-Json @{
        type = 'view'
        title = '剪贴板统计'
        rows = @(
            @{ app = '最近统计'; title = $script:lastTitle; detail = $script:lastDetail; command = 'stats'; badge = '刷新' }
        )
    }
}

function Update-Stats {
    try {
        $text = [System.Windows.Forms.Clipboard]::GetText()
        if ($null -eq $text) { $text = '' }
        $chars = $text.Length
        $lineCount = 0
        if ($chars -gt 0) { $lineCount = @($text -split "`r?`n").Count }
        $words = 0
        if ($text.Trim().Length -gt 0) { $words = @($text.Trim() -split '\s+').Count }
        $script:lastBody = ('字符 {0} · 行 {1} · 词 {2}' -f $chars, $lineCount, $words)
        if ($chars -eq 0) { $script:lastBody = '剪贴板里没有文本（或只有文件/图片）。' }
        $script:lastTitle = $script:lastBody
        $script:lastDetail = ('{0} 更新 · 点本行重新统计' -f (Get-Date -Format 'HH:mm:ss'))
        Send-Json @{ type = 'status'; text = ('上次：字符 {0} / 行 {1}' -f $chars, $lineCount) }
        Send-View
        return $true
    } catch {
        $script:lastTitle = '读取剪贴板失败'
        $script:lastDetail = $_.Exception.Message
        Send-View
        return $false
    }
}

Send-Json @{ type = 'status'; text = '已就绪（剪贴板增强）' }
[void](Update-Stats)

while ($true) {
    $line = [Console]::In.ReadLine()
    if ($null -eq $line) { break }
    if ($line.Trim().Length -eq 0) { continue }
    try { $msg = $line | ConvertFrom-Json } catch { continue }

    if ($msg.type -eq 'command' -and $msg.id -eq 'stats') {
        [void](Update-Stats)
    }
    elseif ($msg.type -eq 'activate') {
        # 点开/再次点击剪贴板页：刷新统计（不弹通知；结果直接显示在剪贴板页内）。
        [void](Update-Stats)
    }
    elseif ($msg.type -eq 'stop') {
        break
    }
}
