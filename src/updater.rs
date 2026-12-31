//! v0.27.0：应用内在线更新。
//!
//! 流程（稳定通道）：
//!   1. 读取 GitHub Release 资产 `latest.json` 与 `latest.json.sig`；
//!   2. 用编译进程序的 Ed25519 公钥验证 manifest（不依赖 Windows 自签名证书）；
//!   3. 语义版本比较；仅 stable、仅更新版本；
//!   4. `curl.exe`（Win10 1803+ 自带）下载 exe 到 `%LOCALAPPDATA%\MLand\updates\vX\mland-new.exe`，
//!      校验大小与 SHA-256；
//!   5. 用户确认后把当前 exe 复制为 `mland-updater-<pid>.exe`，以 `--apply-update` 启动；
//!      当前应用走正常 `WM_CLOSE` 退出；helper 等父进程结束后把旧 exe 改名 `.old`、
//!      复制新 exe 到原路径并启动；失败则回滚旧 exe；
//!   6. 新版本启动后清理 `.old` / 旧 helper。
//!
//! 设置窗「系统 → 关于」里的 Info 行显示状态、Action 行触发检查/安装；
//! `--check-update` / `--install-update` 是给自动化/诊断用的 CLI 入口。
//! 测试环境可用 `MLAND_UPDATE_MANIFEST_URL` / `MLAND_UPDATE_ROOT` 指向本地服务。

use std::fs;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_ICONERROR, MB_ICONQUESTION, MB_OK, MB_YESNO,
};

/// 官方更新清单（GitHub Releases latest 资产；不经过 API，无未登录限流）。
const DEFAULT_MANIFEST_URL: &str =
    "https://github.com/xxpxqbjqtd-commi/mland/releases/latest/download/latest.json";
/// 更新签名公钥（Ed25519，32 字节 hex；私钥离线保存，不在仓库/二进制里）。
const PUBLIC_KEY_HEX: &str = "ce743a9b0f2a444c53813609ec958792bea58726566248a0d6b2691a811655ac";
const OFFICIAL_ASSET_PREFIX: &str =
    "https://github.com/xxpxqbjqtd-commi/mland/releases/download/";
const UPDATE_CHANNEL: &str = "stable";
/// `CREATE_NO_WINDOW`：避免 curl / helper 闪黑框。
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_ASSET_BYTES: u64 = 128 * 1024 * 1024;

static BUSY: AtomicBool = AtomicBool::new(false);
static AUTO_CHECK_STARTED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Asset {
    name: String,
    url: String,
    size: u64,
    sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Manifest {
    version: String,
    tag: String,
    channel: String,
    notes: String,
    asset: Asset,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Idle,
    Checking,
    Available,
    Downloading,
    Ready,
    Latest,
    Error,
}

struct State {
    phase: Phase,
    zh: &'static str,
    en: &'static str,
    ready: Option<(Manifest, PathBuf)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            zh: "尚未检查更新",
            en: "Not checked yet",
            ready: None,
        }
    }
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State::default()))
}

fn lang_is_en() -> bool {
    matches!(crate::i18n::lang(), crate::i18n::Lang::En)
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn set_status(phase: Phase, zh: String, en: String) {
    let zh = leak(zh);
    let en = leak(en);
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    st.phase = phase;
    st.zh = zh;
    st.en = en;
}

fn set_ready(manifest: Manifest, new_path: PathBuf) {
    let zh = leak(format!(
        "新版本 v{} 已下载并通过校验，点击「检查更新」确认安装",
        manifest.version
    ));
    let en = leak(format!(
        "v{} downloaded and verified; click Check update to install",
        manifest.version
    ));
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    st.phase = Phase::Ready;
    st.zh = zh;
    st.en = en;
    st.ready = Some((manifest, new_path));
}

fn ready_snapshot() -> Option<(Manifest, PathBuf)> {
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .ready
        .clone()
}

/// 设置窗 Info 行文案（`settings_content::rows_for` 要求 `&'static str`）。
pub(crate) fn status_text(lang: crate::i18n::Lang) -> &'static str {
    let st = state().lock().unwrap_or_else(|e| e.into_inner());
    if matches!(lang, crate::i18n::Lang::En) {
        st.en
    } else {
        st.zh
    }
}

fn refresh_ui() {
    crate::settings_ui::request_content_refresh();
}

fn log(msg: impl AsRef<str>) {
    crate::logline!("updater {}", msg.as_ref());
}

fn updater_log(msg: &str) {
    let Ok(root) = update_root() else { return };
    let _ = fs::create_dir_all(&root);
    let line = format!(
        "[{}] {}\n",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        msg
    );
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("updater.log"))
    {
        let _ = f.write_all(line.as_bytes());
    }
}

// ---------------------------------------------------------------- 纯逻辑 / 解析 / 校验

fn manifest_url() -> String {
    std::env::var("MLAND_UPDATE_MANIFEST_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_MANIFEST_URL.to_string())
}

fn signature_url(manifest_url: &str) -> String {
    if let Ok(u) = std::env::var("MLAND_UPDATE_SIG_URL") {
        if !u.trim().is_empty() {
            return u;
        }
    }
    format!("{manifest_url}.sig")
}

fn is_test_manifest_override() -> bool {
    std::env::var("MLAND_UPDATE_MANIFEST_URL")
        .ok()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

fn asset_url_allowed(url: &str) -> bool {
    if url.starts_with(OFFICIAL_ASSET_PREFIX) {
        return true;
    }
    if is_test_manifest_override() {
        return url.starts_with("https://")
            || url.starts_with("http://127.0.0.1:")
            || url.starts_with("http://localhost:");
    }
    false
}

fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim().trim_start_matches('v');
    let mut it = s.split('.');
    let mut out = [0u64; 3];
    for slot in &mut out {
        let part = it.next()?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    if it.next().is_some() {
        return None;
    }
    Some((out[0], out[1], out[2]))
}

fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(c), Some(cur)) => c > cur,
        _ => false,
    }
}

fn hex_decode(s: &str, expected_bytes: usize) -> Result<Vec<u8>, String> {
    let s = s.trim();
    if s.len() != expected_bytes * 2 {
        return Err(format!(
            "hex length {} != {}",
            s.len(),
            expected_bytes * 2
        ));
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(expected_bytes);
    for pair in bytes.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16).ok_or("invalid hex")?;
        let lo = (pair[1] as char).to_digit(16).ok_or("invalid hex")?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn verify_manifest_signature(manifest_bytes: &[u8], sig_hex: &str) -> Result<(), String> {
    let key_bytes = hex_decode(PUBLIC_KEY_HEX, 32)?;
    let key_arr: [u8; 32] = key_bytes
        .as_slice()
        .try_into()
        .map_err(|_| "public key length".to_string())?;
    let verifying_key = VerifyingKey::from_bytes(&key_arr)
        .map_err(|e| format!("invalid embedded public key: {e}"))?;
    let sig_bytes = hex_decode(sig_hex, 64).map_err(|e| format!("bad signature: {e}"))?;
    let sig_arr: [u8; 64] = sig_bytes
        .as_slice()
        .try_into()
        .map_err(|_| "signature length".to_string())?;
    let signature = Signature::from_bytes(&sig_arr);
    verifying_key
        .verify_strict(manifest_bytes, &signature)
        .map_err(|e| format!("signature verification failed: {e}"))
}

fn parse_manifest(bytes: &[u8]) -> Result<Manifest, String> {
    let v: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| format!("invalid manifest JSON: {e}"))?;
    let schema = v.get("schema").and_then(|x| x.as_u64()).unwrap_or(1);
    if schema != 1 {
        return Err(format!("unsupported manifest schema {schema}"));
    }
    let version = v
        .get("version")
        .and_then(|x| x.as_str())
        .ok_or("manifest missing version")?
        .to_string();
    if parse_version(&version).is_none() {
        return Err(format!("invalid manifest version {version:?}"));
    }
    let tag = v
        .get("tag")
        .and_then(|x| x.as_str())
        .ok_or("manifest missing tag")?
        .to_string();
    if tag != format!("v{version}") {
        return Err(format!("manifest tag {tag:?} != v{version}"));
    }
    let channel = v
        .get("channel")
        .and_then(|x| x.as_str())
        .unwrap_or(UPDATE_CHANNEL)
        .to_string();
    if channel != UPDATE_CHANNEL {
        return Err(format!("manifest channel {channel:?} is not stable"));
    }
    let notes = v
        .get("notes")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let asset = v.get("asset").ok_or("manifest missing asset")?;
    let name = asset
        .get("name")
        .and_then(|x| x.as_str())
        .ok_or("asset missing name")?
        .to_string();
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.chars().any(|c| c.is_control())
    {
        return Err(format!("unsafe asset name {name:?}"));
    }
    let url = asset
        .get("url")
        .and_then(|x| x.as_str())
        .ok_or("asset missing url")?
        .to_string();
    if !asset_url_allowed(&url) {
        return Err(format!("asset url not allowed: {url}"));
    }
    let size = asset
        .get("size")
        .and_then(|x| x.as_u64())
        .ok_or("asset missing size")?;
    if size == 0 || size > MAX_ASSET_BYTES {
        return Err(format!("asset size out of range: {size}"));
    }
    let sha256 = asset
        .get("sha256")
        .and_then(|x| x.as_str())
        .ok_or("asset missing sha256")?
        .to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("asset sha256 is not 64 hex chars".to_string());
    }
    Ok(Manifest {
        version,
        tag,
        channel,
        notes,
        asset: Asset {
            name,
            url,
            size,
            sha256,
        },
    })
}

fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

// ---------------------------------------------------------------- HTTP / 文件

fn run_curl_bytes(url: &str, max_time_secs: u64) -> Result<Vec<u8>, String> {
    let out = Command::new("curl.exe")
        .args([
            "-fsSL",
            "--connect-timeout",
            "8",
            "--max-time",
            &max_time_secs.to_string(),
            url,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("curl.exe unavailable: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg: String = err.trim().chars().take(180).collect();
        return Err(format!(
            "network error (curl {}): {msg}",
            out.status.code().unwrap_or(-1)
        ));
    }
    Ok(out.stdout)
}

fn run_curl_to_file(
    url: &str,
    dest: &Path,
    max_time_secs: u64,
    expected_size: u64,
) -> Result<(), String> {
    if expected_size > MAX_ASSET_BYTES {
        return Err("asset too large".to_string());
    }
    let out = Command::new("curl.exe")
        .args([
            "-fsSL",
            "--connect-timeout",
            "10",
            "--max-time",
            &max_time_secs.to_string(),
            "-o",
        ])
        .arg(dest)
        .arg(url)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("curl.exe unavailable: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg: String = err.trim().chars().take(180).collect();
        let _ = fs::remove_file(dest);
        return Err(format!(
            "download failed (curl {}): {msg}",
            out.status.code().unwrap_or(-1)
        ));
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex_encode(&h.finalize()))
}

fn update_root() -> Result<PathBuf, String> {
    if let Ok(root) = std::env::var("MLAND_UPDATE_ROOT") {
        if !root.trim().is_empty() {
            return Ok(PathBuf::from(root));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return Ok(PathBuf::from(local).join("MLand").join("updates"));
    }
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    Ok(exe
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("updates"))
}

fn fetch_manifest() -> Result<(Manifest, String), String> {
    let url = manifest_url();
    let sig_url = signature_url(&url);
    log(format!("manifest get url={url}"));
    let bytes = run_curl_bytes(&url, 25)
        .or_else(|_| {
            std::thread::sleep(Duration::from_millis(700));
            run_curl_bytes(&url, 25)
        })
        .map_err(|e| format!("无法获取更新清单：{e}"))?;
    let sig_bytes: Vec<u8> = run_curl_bytes(&sig_url, 15)
        .map_err(|e| format!("无法获取更新签名：{e}"))?;
    let sig_text = String::from_utf8_lossy(&sig_bytes);
    verify_manifest_signature(&bytes, &sig_text)?;
    let manifest = parse_manifest(&bytes)?;
    log(format!(
        "manifest ok version={} tag={} channel={} asset={} size={} sha256={}",
        manifest.version,
        manifest.tag,
        manifest.channel,
        manifest.asset.name,
        manifest.asset.size,
        manifest.asset.sha256
    ));
    Ok((manifest, sig_text.trim().to_string()))
}

fn download_and_verify(manifest: &Manifest) -> Result<PathBuf, String> {
    let root = update_root()?;
    let dir = root.join(format!("v{}", manifest.version));
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let part = dir.join("mland-new.exe.part");
    let final_path = dir.join("mland-new.exe");
    let _ = fs::remove_file(&part);
    log(format!("download begin url={}", manifest.asset.url));
    run_curl_to_file(&manifest.asset.url, &part, 300, manifest.asset.size)?;
    let meta = fs::metadata(&part).map_err(|e| format!("download missing: {e}"))?;
    if meta.len() != manifest.asset.size {
        let _ = fs::remove_file(&part);
        return Err(format!(
            "文件大小不符：实际 {} 字节，清单 {} 字节",
            meta.len(),
            manifest.asset.size
        ));
    }
    let got = sha256_file(&part)?;
    if !got.eq_ignore_ascii_case(&manifest.asset.sha256) {
        let _ = fs::remove_file(&part);
        return Err(format!(
            "SHA-256 不符：实际 {got}，清单 {}",
            manifest.asset.sha256
        ));
    }
    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    fs::rename(&part, &final_path).map_err(|e| format!("rename downloaded exe: {e}"))?;
    log(format!("download verified bytes={} path={}", meta.len(), final_path.display()));
    Ok(final_path)
}

// ---------------------------------------------------------------- helper / 替换

fn forward_test_args() -> Vec<std::ffi::OsString> {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if let Some(pos) = args.iter().position(|a| a == "--test-instance-isolated") {
        if let Some(tag) = args.get(pos + 1) {
            return vec![args[pos].clone(), tag.clone()];
        }
    }
    Vec::new()
}

fn launch_helper(new_path: &Path, manifest: &Manifest) -> Result<PathBuf, String> {
    let current = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let target = current.canonicalize().unwrap_or_else(|_| current.clone());
    let root = update_root()?;
    fs::create_dir_all(&root).map_err(|e| format!("create {}: {e}", root.display()))?;
    let helper = root.join(format!("mland-updater-{}.exe", std::process::id()));
    fs::copy(&target, &helper).map_err(|e| format!("copy updater helper: {e}"))?;
    let mut cmd = Command::new(&helper);
    cmd.arg("--apply-update")
        .arg(new_path)
        .arg(&target)
        .arg(std::process::id().to_string())
        .arg(&manifest.asset.sha256);
    for a in forward_test_args() {
        cmd.arg(a);
    }
    cmd.current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    let child = cmd
        .spawn()
        .map_err(|e| format!("start updater helper {}: {e}", helper.display()))?;
    log(format!(
        "helper started pid={} helper={} target={} new={}",
        child.id(),
        helper.display(),
        target.display(),
        new_path.display()
    ));
    updater_log(&format!(
        "helper spawned pid={} new={} target={}",
        child.id(),
        new_path.display(),
        target.display()
    ));
    Ok(helper)
}

fn wait_for_parent(pid: u32) {
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(h, 30_000);
            let _ = CloseHandle(h);
        }
    }
    // 给父进程释放文件句柄/互斥体一点时间。
    std::thread::sleep(Duration::from_millis(250));
}

fn run_apply_update(
    new_path: &Path,
    target: &Path,
    parent_pid: u32,
    expected_sha: &str,
    extra_args: &[std::ffi::OsString],
) -> i32 {
    updater_log(&format!(
        "apply begin parent={} new={} target={}",
        parent_pid,
        new_path.display(),
        target.display()
    ));
    if !new_path.exists() {
        updater_log("apply fail: new exe missing");
        return 2;
    }
    match sha256_file(new_path) {
        Ok(got) if got.eq_ignore_ascii_case(expected_sha) => {}
        Ok(got) => {
            updater_log(&format!("apply fail: sha mismatch got={got}"));
            return 3;
        }
        Err(e) => {
            updater_log(&format!("apply fail: hash error {e}"));
            return 3;
        }
    }
    wait_for_parent(parent_pid);
    let old = target.with_extension("exe.old");
    let _ = fs::remove_file(&old);
    if let Err(e) = fs::rename(target, &old) {
        updater_log(&format!("apply fail: rename old: {e}"));
        return 4;
    }
    let copy_ok = fs::copy(new_path, target).is_ok();
    if !copy_ok {
        let _ = fs::rename(&old, target);
        updater_log("apply fail: copy new exe failed; rolled back");
        return 5;
    }
    let mut cmd = Command::new(target);
    if let Some(dir) = target.parent() {
        cmd.current_dir(dir);
    }
    for a in extra_args {
        cmd.arg(a);
    }
    let spawned = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match spawned {
        Ok(child) => {
            updater_log(&format!(
                "apply ok; new pid={}; target={}",
                child.id(),
                target.display()
            ));
            // 旧 exe 已不再运行；尽力删除，失败留给下次启动清理。
            let _ = fs::remove_file(&old);
            0
        }
        Err(e) => {
            let _ = fs::remove_file(target);
            let _ = fs::rename(&old, target);
            updater_log(&format!("apply fail: start new exe failed {e}; rolled back"));
            6
        }
    }
}

/// 在 `run()` 最早期调用：识别 helper 模式 `--apply-update ...`，不走正常 GUI/单实例。
pub(crate) fn try_apply_update_mode() -> Option<i32> {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let Some(pos) = args.iter().position(|a| a == "--apply-update") else {
        return None;
    };
    let rest = &args[pos + 1..];
    if rest.len() < 4 {
        updater_log("apply fail: bad arguments");
        return Some(2);
    }
    let new_path = PathBuf::from(&rest[0]);
    let target = PathBuf::from(&rest[1]);
    let parent_pid = rest[2].to_string_lossy().parse::<u32>().unwrap_or(0);
    let expected_sha = rest[3].to_string_lossy().to_string();
    Some(run_apply_update(
        &new_path,
        &target,
        parent_pid,
        &expected_sha,
        &rest[4..],
    ))
}

/// 新版本启动时清理上次更新遗留的 `.old` 与旧 helper 文件。
pub(crate) fn cleanup_stale_files() {
    if let Ok(exe) = std::env::current_exe() {
        let old = exe.with_extension("exe.old");
        let _ = fs::remove_file(old);
    }
    if let Ok(root) = update_root() {
        if let Ok(rd) = fs::read_dir(&root) {
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().to_string();
                if name.starts_with("mland-updater-") && name.ends_with(".exe") {
                    let _ = fs::remove_file(ent.path());
                }
            }
        }
    }
}

// ---------------------------------------------------------------- UI / 状态机

fn fail_status(zh: String, en: String) {
    log(format!("error zh={zh} en={en}"));
    set_status(Phase::Error, zh, en);
    refresh_ui();
}

fn confirm_and_apply(manifest: &Manifest, new_path: &Path) {
    let (text, fail_prefix) = if lang_is_en() {
        (
            format!(
                "MLand v{} is downloaded and signature/SHA-256 verified.\n\nRestart MLand now to finish updating?\n\n{}",
                manifest.version, manifest.notes
            ),
            "Could not start the updater helper:\n",
        )
    } else {
        (
            format!(
                "新版本 v{} 已下载，并通过签名与 SHA-256 校验。\n\n是否立即重启 MLand 并完成更新？\n\n{}",
                manifest.version, manifest.notes
            ),
            "无法启动更新助手：\n",
        )
    };
    let owner = crate::settings_ui::window_handle();
    let yes = crate::file_pick::message_box(
        owner,
        &text,
        "MLand 更新",
        MB_YESNO | MB_ICONQUESTION,
    ) == IDYES.0;
    if !yes {
        set_ready(manifest.clone(), new_path.to_path_buf());
        refresh_ui();
        log("user deferred install (ready state kept)");
        return;
    }
    match launch_helper(new_path, manifest) {
        Ok(_) => {
            log("request graceful exit for update");
            if !crate::request_update_exit() {
                fail_status(
                    "无法请求主窗口退出，更新未执行".to_string(),
                    "Could not request app exit; update not applied".to_string(),
                );
            }
        }
        Err(e) => {
            let msg = format!("{fail_prefix}{e}");
            let _ = crate::file_pick::message_box(
                owner,
                &msg,
                "MLand 更新失败",
                MB_OK | MB_ICONERROR,
            );
            fail_status(
                format!("启动更新助手失败：{e}"),
                format!("Failed to start updater helper: {e}"),
            );
        }
    }
}

fn manual_flow() {
    // 已下载校验过：直接确认安装，不重复下载。
    if let Some((manifest, new_path)) = ready_snapshot() {
        if new_path.exists() {
            confirm_and_apply(&manifest, &new_path);
            return;
        }
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        st.ready = None;
    }
    set_status(
        Phase::Checking,
        "正在检查更新…".to_string(),
        "Checking for updates…".to_string(),
    );
    refresh_ui();
    let manifest = match fetch_manifest() {
        Ok((m, _)) => m,
        Err(e) => {
            fail_status(format!("检查更新失败：{e}"), format!("Update check failed: {e}"));
            return;
        }
    };
    if !is_newer(&manifest.version, current_version()) {
        log(format!(
            "already latest current={} manifest={}",
            current_version(),
            manifest.version
        ));
        set_status(
            Phase::Latest,
            format!("已是最新版本 v{}", current_version()),
            format!("Up to date (v{})", current_version()),
        );
        refresh_ui();
        return;
    }
    set_status(
        Phase::Downloading,
        format!("发现新版本 v{}，正在下载…", manifest.version),
        format!("New version v{} found; downloading…", manifest.version),
    );
    refresh_ui();
    let new_path = match download_and_verify(&manifest) {
        Ok(p) => p,
        Err(e) => {
            fail_status(format!("下载更新失败：{e}"), format!("Update download failed: {e}"));
            return;
        }
    };
    set_ready(manifest.clone(), new_path.clone());
    refresh_ui();
    confirm_and_apply(&manifest, &new_path);
}

/// 设置窗「检查更新」按钮：后台检查/下载，完成后弹确认框。
pub(crate) fn manual_update_action() {
    if BUSY.swap(true, Ordering::SeqCst) {
        log("manual check ignored: updater busy");
        return;
    }
    std::thread::spawn(|| {
        manual_flow();
        BUSY.store(false, Ordering::SeqCst);
    });
}

/// 启动后后台静默检查一次；发现新版本只更新设置窗状态，不自动下载/安装。
pub(crate) fn start_background_auto_check() {
    if AUTO_CHECK_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        if BUSY.swap(true, Ordering::SeqCst) {
            return;
        }
        let result = fetch_manifest();
        match result {
            Ok((m, _)) => {
                if is_newer(&m.version, current_version()) {
                    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
                    if matches!(st.phase, Phase::Idle | Phase::Latest) {
                        let zh = leak(format!(
                            "发现新版本 v{}，点击「检查更新」安装",
                            m.version
                        ));
                        let en = leak(format!(
                            "New version v{} available; click Check update",
                            m.version
                        ));
                        st.phase = Phase::Available;
                        st.zh = zh;
                        st.en = en;
                    }
                    drop(st);
                    refresh_ui();
                } else {
                    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
                    if st.phase == Phase::Idle {
                        st.phase = Phase::Latest;
                        st.zh = "已是最新版本";
                        st.en = "Up to date";
                    }
                    drop(st);
                    refresh_ui();
                }
                log(format!("auto check ok manifest={}", m.version));
            }
            Err(e) => log(format!("auto check skipped: {e}")),
        }
        BUSY.store(false, Ordering::SeqCst);
    });
}

// ---------------------------------------------------------------- CLI（诊断 / 自动化）

fn cli_wants_install() -> Option<bool> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--check-update") {
        return Some(false);
    }
    if args.iter().any(|a| a == "--install-update") {
        return Some(true);
    }
    None
}

/// `--check-update`：只检查并写日志；`--install-update`：检查→下载→校验→启动 helper 后退出。
pub(crate) fn cli_update_mode() -> Option<i32> {
    let install = cli_wants_install()?;
    let code = match fetch_manifest() {
        Ok((m, _)) => {
            if is_newer(&m.version, current_version()) {
                log(format!(
                    "cli check newer current={} manifest={} install={}",
                    current_version(),
                    m.version,
                    install
                ));
                if !install {
                    0
                } else {
                    match download_and_verify(&m) {
                        Ok(p) => match launch_helper(&p, &m) {
                            Ok(_) => {
                                log("cli install helper launched; exiting parent");
                                0
                            }
                            Err(e) => {
                                log(format!("cli install launch failed: {e}"));
                                1
                            }
                        },
                        Err(e) => {
                            log(format!("cli install download failed: {e}"));
                            1
                        }
                    }
                }
            } else {
                log(format!(
                    "cli check up to date current={} manifest={}",
                    current_version(),
                    m.version
                ));
                0
            }
        }
        Err(e) => {
            log(format!("cli update failed: {e}"));
            1
        }
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare_semver_triplets() {
        assert!(is_newer("0.27.0", "0.26.22"));
        assert!(is_newer("0.26.23", "0.26.22"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("0.26.22", "0.26.22"));
        assert!(!is_newer("0.26.21", "0.26.22"));
        assert!(!is_newer("0.27", "0.26.22"));
        assert!(!is_newer("0.27.0-beta", "0.26.22"));
        assert_eq!(parse_version("v0.27.0"), Some((0, 27, 0)));
    }

    #[test]
    fn ed25519_signature_vector_and_tamper_rejection() {
        let msg = b"mland-update-test-vector";
        let sig = "45bbfa8fc181d03cfe22ad1e4bc7c7f03225ead903ef2bedd3febc70ff8d51fad3b8a6ff9752626fc8e3a2fc0de741e83708f188c344a9055e0848c81625410e";
        assert!(verify_manifest_signature(msg, sig).is_ok());
        assert!(verify_manifest_signature(b"mland-update-test-vectoX", sig).is_err());
        assert!(verify_manifest_signature(msg, &sig.replace('4', "5")).is_err());
    }

    #[test]
    fn manifest_parse_happy_and_rejections() {
        let good = br#"{
            "schema": 1, "version": "99.0.0", "tag": "v99.0.0", "channel": "stable",
            "asset": {
                "name": "mland-99.0.0.exe",
                "url": "https://github.com/xxpxqbjqtd-commi/mland/releases/download/v99.0.0/mland-99.0.0.exe",
                "size": 123, "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }
        }"#;
        let m = parse_manifest(good).expect("valid manifest");
        assert_eq!(m.version, "99.0.0");
        assert_eq!(m.asset.size, 123);

        let bad_channel = std::str::from_utf8(good).unwrap().replace("stable", "beta");
        assert!(parse_manifest(bad_channel.as_bytes()).is_err());
        let bad_tag = std::str::from_utf8(good).unwrap().replace("v99.0.0", "v98.0.0");
        assert!(parse_manifest(bad_tag.as_bytes()).is_err());
        let bad_url = std::str::from_utf8(good).unwrap().replace(
            "https://github.com/xxpxqbjqtd-commi/mland/releases/download/v99.0.0/mland-99.0.0.exe",
            "https://evil.example/mland.exe",
        );
        assert!(parse_manifest(bad_url.as_bytes()).is_err());
        let bad_sha = std::str::from_utf8(good).unwrap().replace(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "xyz",
        );
        assert!(parse_manifest(bad_sha.as_bytes()).is_err());
    }

    #[test]
    fn asset_url_is_restricted_to_official_release() {
        assert!(asset_url_allowed(
            "https://github.com/xxpxqbjqtd-commi/mland/releases/download/v0.27.0/mland-0.27.0.exe"
        ));
        assert!(!asset_url_allowed("https://evil.example/mland.exe"));
        assert!(!asset_url_allowed("http://github.com/xxpxqbjqtd-commi/mland/x"));
    }
}
