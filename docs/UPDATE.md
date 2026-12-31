# 在线更新协议与发版流程（v0.27.0）

## 概述

MLand 使用 **GitHub Releases + 签名 manifest** 作为更新源，不依赖未登录 GitHub API，也不依赖 Authenticode 公钥信任：

- 主程序内置 Ed25519 公钥（`src/updater.rs::PUBLIC_KEY_HEX`）。
- 每个稳定版本发布 `mland-<version>.exe`、`latest.json`、`latest.json.sig`。
- 应用在启动时后台检查，也可在 **设置 → 系统 → 关于 → 检查更新** 手动触发。

## Manifest 格式

`latest.json`（UTF-8，建议无 BOM、LF；签名字节必须与实际上传的文件完全一致）：

```json
{
  "schema": 1,
  "version": "0.27.0",
  "tag": "v0.27.0",
  "channel": "stable",
  "published_at": "2026-12-31T17:20:00Z",
  "notes": "本次更新的简短说明",
  "asset": {
    "name": "mland-0.27.0.exe",
    "url": "https://github.com/xxpxqbjqtd-commi/mland/releases/download/v0.27.0/mland-0.27.0.exe",
    "size": 5322752,
    "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
  }
}
```

校验规则：

| 字段 | 规则 |
|---|---|
| `schema` | 必须为 `1` |
| `version` | 三段数字 `X.Y.Z`；必须高于当前 `CARGO_PKG_VERSION` |
| `tag` | 必须等于 `v{version}` |
| `channel` | 必须为 `stable` |
| `asset.name` | 非空，无 `/`、`\`、`..`、控制字符 |
| `asset.url` | 必须以 `https://github.com/xxpxqbjqtd-commi/mland/releases/download/` 开头（测试模式除外） |
| `asset.size` | 1..=128MB，且下载后文件大小必须精确相等 |
| `asset.sha256` | 64 位 hex；下载后 SHA-256 必须精确匹配 |
| `latest.json.sig` | 对 `latest.json` 原始字节的 Ed25519 签名，64 字节 hex（128 字符） |

`latest.json` 必须作为资产挂载在 GitHub **最新非 prerelease、非 draft Release** 上；应用从以下地址读取：

```text
https://github.com/xxpxqbjqtd-commi/mland/releases/latest/download/latest.json
https://github.com/xxpxqbjqtd-commi/mland/releases/latest/download/latest.json.sig
```

## 签名密钥

- 公钥（源码内）：`ce743a9b0f2a444c53813609ec958792bea58726566248a0d6b2691a811655ac`
- 私钥：离线保存的 Ed25519 PEM（不得提交到仓库、CI 日志或 Release 资产）。
- 当前密钥的备份/交接由项目维护者负责。若轮换密钥，必须把新公钥发布到下一次旧版本可验证的更新中（先发一个带新旧双公钥验证的过渡版本，再切换）。

签名命令示例（Git for Windows 自带的 OpenSSL）：

```powershell
& 'C:\Program Files\Git\usr\bin\openssl.exe' pkeyutl `
  -sign -inkey <private-key.pem> -rawin `
  -in latest.json -out latest.json.sig.bin

# 将二进制签名转为 hex 文本 latest.json.sig（应用读取 hex）
$bytes = [IO.File]::ReadAllBytes('latest.json.sig.bin')
($bytes | ForEach-Object { $_.ToString('x2') }) -join '' |
  Set-Content -Encoding ascii latest.json.sig -NoNewline
```

校验签名（发布前自检）：

```powershell
& 'C:\Program Files\Git\usr\bin\openssl.exe' pkeyutl `
  -verify -pubin -inkey <public-key.der> -keyform DER -rawin `
  -in latest.json -sigfile latest.json.sig.bin
```

## 发版步骤

1. 更新 `Cargo.toml` / `Cargo.lock` 的版本号（例如 `0.27.0`），更新 `CHANGELOG.md` 与 README 的版本说明。
2. 运行：

   ```powershell
   cargo check --bin mland --target x86_64-pc-windows-gnu
   cargo test --bin mland --target x86_64-pc-windows-gnu
   cargo build --release --bin mland --target x86_64-pc-windows-gnu
   ```

   推荐 release 参数（与 v0.27.0 相同）：

   ```powershell
   $env:CARGO_PROFILE_RELEASE_OPT_LEVEL='2'
   $env:CARGO_PROFILE_RELEASE_LTO='false'
   $env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS='16'
   $env:CARGO_INCREMENTAL='0'
   ```

3. 复制产物为 `mland-<version>.exe`，计算大小与 SHA-256。
4. 生成 `latest.json`（`asset.url` 必须是最终 GitHub Release 资产 URL）并用离线私钥签名。
5. 提交并推送源码（`main`），打 tag `v<version>`。
6. 创建 Release（非 draft / 非 prerelease）并上传 3 个资产：

   ```powershell
   gh release create v0.27.0 `
     --repo xxpxqbjqtd-commi/mland `
     --title "MLand v0.27.0" `
     --notes-file release-notes.md `
     dist/mland-0.27.0.exe `
     dist/latest.json `
     dist/latest.json.sig
   ```

7. 验证：`gh release view v0.27.0 --repo xxpxqbjqtd-commi/mland`；从另一台机器/隔离副本运行 `mland.exe --check-update`，再用本地 HTTP 清单做完整替换 E2E。

> `latest.json` 必须由最终版本号对应的 Release 提供；不要在一个旧 Release 上替换 latest.json 来“推送”新版本（`releases/latest` 永远指向最新正式 Release 的资产）。

## 本地端到端测试

1. 准备 `mland-0.27.1.exe`（与当前版本同内容即可，只需版本号更高）、`latest.json`、`latest.json.sig`，放到本机 HTTP 服务目录。
2. 启动服务：`python -m http.server 18770 --bind 127.0.0.1 --directory <dir>`。
3. 把当前 release exe 复制到临时目录 `app\mland.exe`；设置：

   ```powershell
   $env:MLAND_UPDATE_MANIFEST_URL='http://127.0.0.1:18770/latest.json'
   $env:MLAND_UPDATE_ROOT='<temp>\updates'
   .\app\mland.exe --install-update --test-instance-isolated e2e-up
   ```

4. 观察 `updates\updater.log` 出现 `apply ok`，`app\mland.exe` 的 mtime 更新且新进程启动；原版本 helper 失败时应回滚 `.old`。
5. 测试后结束隔离实例、停止 HTTP 服务并清理临时目录。`MLAND_UPDATE_MANIFEST_URL` / `MLAND_UPDATE_ROOT` 仅用于测试，生产默认值见 `src/updater.rs`。

## 边界与失败模式

- 网络失败/签名失败/hash 不符/大小不符：保留旧版本，不启动 helper，设置窗显示错误。
- 下载到一半崩溃/断电：只留下 `.part`，不会替换目标 exe；下次可重试。
- 目标目录不可写、exe 被其他进程占用：helper 改名/复制失败，返回非零并保留旧 exe。
- 新版本启动失败：helper 把 `mland.exe.old` 改回 `mland.exe`。
- 更新仅替换主 exe；不覆盖用户的 `settings.json`、插件目录或 `%APPDATA%\MLand` 数据。
- `--check-update` 为只读检查；`--install-update` 会执行替换，建议先使用应用内按钮或关闭其他正在运行的实例。
