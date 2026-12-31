//! v0.6.13 独立消息通道控制器：shell hook 闪动 → 后台 UIA 快照 → 主线程 ingest。
//!
//! - `ShellFlash` 在独立线程收 `HSHELL_FLASH`；控制器在另一后台线程做 UIA 快照（避免 UI 卡顿）；
//! - QQ / 微信各自开关；`poll_fallback` 时每 5s 主动快照一次（仅当进程在 + 岛可见）；
//! - 主线程 `poll()` 非阻塞取 `ChannelMessage`，与系统通知去重后交给 `main::ingest_channel`。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::shell_flash::{FlashApp, ShellFlash};

/// v0.6.13：通道消息中性结构（qq/wechat 各自有自己的结构，接线层转换到这里）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelMessage {
    pub app: &'static str,
    pub title: String,
    pub body: String,
    pub row_key: String,
    pub aumid: String,
}

impl ChannelMessage {
    pub fn to_notice(&self, now_ms: u64) -> crate::notifications::Notice {
        crate::notifications::Notice {
            app: self.app.to_string(),
            aumid: self.aumid.to_string(),
            title: self.title.clone(),
            body: self.body.clone(),
            notify_id: 0,
            time_ms: now_ms,
            channel_row_key: Some(self.row_key.clone()),
            launch_url: None,
        }
    }
}

/// v0.6.18：通用降级消息的 row_key 哨兵（点击时只唤醒应用窗口，不打开具体会话）。
pub const K_GENERIC_ROW_KEY: &str = "__generic__";
/// 通用消息同 app 去重窗口（ms）。
pub const K_GENERIC_DEDUPE_MS: u64 = 30_000;
fn from_wechat(m: crate::wechat_channel::ChannelMessage) -> ChannelMessage {
    ChannelMessage {
        app: if m.app.is_empty() { "微信" } else { m.app },
        title: m.title,
        body: m.body,
        row_key: m.row_key,
        aumid: "Weixin.exe".to_string(),
    }
}

/// 轮询兜底间隔（ms）。
pub const K_CHANNEL_POLL_MS: u64 = 5_000;
// v0.9.2：通用消息正文改由 `src/i18n.rs` 提供（按当前界面语言现取；消息已生成后保留创建时语言）。

/// 是否通用降级消息。
#[allow(dead_code)] // v0.7.1：main.rs 点击接线（v0.7.0 发布后合并）
pub fn is_generic_row_key(key: &str) -> bool {
    key == K_GENERIC_ROW_KEY
}

/// 通用消息是否到期（30s 去重；纯函数，便于单测）。
#[allow(dead_code)]
pub fn generic_due(last_ms: Option<u64>, now_ms: u64, window_ms: u64) -> bool {
    match last_ms {
        None => true,
        Some(last) => now_ms.saturating_sub(last) >= window_ms,
    }
}

/// 构造通用降级消息（title=应用名，body=固定提示，row_key=哨兵）。
#[allow(dead_code)]
pub fn generic_message(app: &'static str) -> ChannelMessage {
    let body = if app.contains("微信") {
        crate::i18n::t(crate::i18n::K_CHANNEL_GENERIC_WECHAT)
    } else {
        crate::i18n::t(crate::i18n::K_CHANNEL_GENERIC)
    };
    ChannelMessage {
        app,
        title: app.to_string(),
        body: body.to_string(),
        row_key: K_GENERIC_ROW_KEY.to_string(),
        aumid: app.to_string(),
    }
}

/// 主线程取结果的节拍（ms）。
pub const K_CHANNEL_DRAIN_MS: u64 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelSettings {
    pub qq_enabled: bool,
    pub wechat_enabled: bool,
    pub poll_fallback: bool,
}

impl Default for ChannelSettings {
    fn default() -> Self {
        Self {
            qq_enabled: true,
            wechat_enabled: true,
            poll_fallback: true,
        }
    }
}

impl ChannelSettings {
    pub fn any_enabled(&self) -> bool {
        self.qq_enabled || self.wechat_enabled
    }
}

enum Job {
    Flash(FlashApp),
    ResetBaseline,
    Stop,
}

struct Shared {
    qq: AtomicBool,
    wechat: AtomicBool,
    fallback: AtomicBool,
    island_visible: Arc<AtomicBool>,
}

/// 通道控制器（主线程持有；内部后台线程不可阻塞 UI）。
pub struct Channels {
    flash: Option<ShellFlash>,
    job_tx: Option<Sender<Job>>,
    out_rx: Receiver<ChannelMessage>,
    worker: Option<std::thread::JoinHandle<()>>,
    shared: Arc<Shared>,
    settings: ChannelSettings,
    installed: bool,
}

impl Channels {
    pub fn new(island_visible: Arc<AtomicBool>) -> Self {
        let (_tx, out_rx) = mpsc::channel::<ChannelMessage>();
        Self {
            flash: None,
            job_tx: None,
            out_rx,
            worker: None,
            shared: Arc::new(Shared {
                qq: AtomicBool::new(true),
                wechat: AtomicBool::new(true),
                fallback: AtomicBool::new(true),
                island_visible,
            }),
            settings: ChannelSettings::default(),
            installed: false,
        }
    }

    pub fn installed(&self) -> bool {
        self.installed
    }

    /// 热应用设置：需要时启动/停止 shell hook 与 worker。
    pub fn apply(&mut self, settings: ChannelSettings) {
        let old = self.settings;
        self.settings = settings;
        self.shared.qq.store(settings.qq_enabled, Ordering::Relaxed);
        self.shared
            .wechat
            .store(settings.wechat_enabled, Ordering::Relaxed);
        self.shared
            .fallback
            .store(settings.poll_fallback, Ordering::Relaxed);
        if !settings.any_enabled() {
            self.stop();
            if old.any_enabled() {
                crate::logline!("channel settings applied qq=0 wechat=0 (channels stopped)");
            }
            return;
        }
        if !self.installed {
            self.start();
        }
        if old != settings {
            if let Some(tx) = self.job_tx.as_ref() {
                let _ = tx.send(Job::ResetBaseline);
            }
            crate::logline!(
                "channel settings applied qq={} wechat={} pollFallback={}",
                settings.qq_enabled as i32,
                settings.wechat_enabled as i32,
                settings.poll_fallback as i32
            );
        }
    }

    fn start(&mut self) {
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let (out_tx, out_rx) = mpsc::channel::<ChannelMessage>();
        self.out_rx = out_rx;
        let shared = self.shared.clone();
        let worker = std::thread::Builder::new()
            .name("mland-channels".to_string())
            .spawn(move || worker_main(job_rx, out_tx, shared))
            .ok();
        let flash = match ShellFlash::start() {
            Ok(f) => {
                crate::logline!("channel shell-hook started");
                Some(f)
            }
            Err(e) => {
                crate::logline!("channel shell-hook start failed: {e} (fallback poll only)");
                None
            }
        };
        self.flash = flash;
        self.job_tx = Some(job_tx);
        self.worker = worker;
        self.installed = true;
    }

    fn stop(&mut self) {
        // v0.6.13：通道停止时让微信模块恢复它改过的辅助功能标志（无副作用）。
        crate::wechat_channel::shutdown_restore();
        if let Some(tx) = self.job_tx.take() {
            let _ = tx.send(Job::Stop);
        }
        if let Some(mut flash) = self.flash.take() {
            flash.stop();
            crate::logline!("channel shell-hook stopped");
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.installed = false;
    }

    /// 验收钩子：模拟一次闪动事件（`--test-channel-flash` 用）。
    pub fn inject_flash(&self, app: FlashApp) {
        if let Some(tx) = self.job_tx.as_ref() {
            let _ = tx.send(Job::Flash(app));
        }
    }

    pub fn set_island_visible(&self, visible: bool) {
        self.shared.island_visible.store(visible, Ordering::Relaxed);
    }

    /// 主线程非阻塞：收闪动事件（转发给 worker）+ 取处理结果。
    pub fn poll(&mut self) -> Vec<ChannelMessage> {
        if let (Some(flash), Some(tx)) = (self.flash.as_ref(), self.job_tx.as_ref()) {
            while let Some(ev) = flash.try_recv() {
                crate::logline!(
                    "channel flash app={} hwnd=0x{:X} age_ms={}",
                    ev.app.as_str(),
                    ev.hwnd,
                    ev.at.elapsed().as_millis()
                );
                let _ = tx.send(Job::Flash(ev.app));
            }
        }
        let mut out = Vec::new();
        while let Ok(msg) = self.out_rx.try_recv() {
            out.push(msg);
        }
        out
    }


}

fn worker_main(job_rx: Receiver<Job>, out_tx: Sender<ChannelMessage>, shared: Arc<Shared>) {
    // v0.7.4：QQ 走通知驱动通道；微信恢复 UIA 独立通道（新版微信不接入 Windows 通知）。
    let mut last_poll = Instant::now();
    let t_worker = Instant::now();
    let mut qq_logged = false;
    let mut wx_running_logged = false;
    let mut last_generic_wechat: Option<u64> = None;
    loop {
        match job_rx.recv_timeout(Duration::from_millis(K_CHANNEL_DRAIN_MS)) {
            Ok(Job::Stop) => break,
            Ok(Job::ResetBaseline) => {
                crate::logline!("channel baseline reset ignored (qq notify-driven; wechat uia since v0.7.4)");
            }
            Ok(Job::Flash(app)) => {
                if app == FlashApp::QQ && shared.qq.load(Ordering::Relaxed) {
                    if !qq_logged {
                        qq_logged = true;
                        crate::logline!("qq channel disabled reason=notify-driven (v0.7.4)");
                    }
                } else if app == FlashApp::WeChat && shared.wechat.load(Ordering::Relaxed) {
                    if crate::wechat_channel::wechat_running() {
                        if crate::wechat_channel::is_wechat_foreground() {
                            // fly-island：微信已在前台时忽略闪动。
                            crate::logline!("wechat flash ignored reason=foreground");
                        } else {
                        if !wx_running_logged {
                            wx_running_logged = true;
                            crate::logline!("wechat channel uia enabled (notify channel has no wechat data)");
                        }
                        // v0.20.4：真实闪动 → 放行“当前选中会话内容变化”启发式；轮询路径用 on_flash() 不放行。
                        let msgs = crate::wechat_channel::on_flash_with_source(true); // v0.20.4: real flash only -> allow selected-change
                        if msgs.is_empty() && !crate::wechat_channel::last_flash_readable() {
                            let now_ms = t_worker.elapsed().as_millis() as u64;
                            if generic_due(last_generic_wechat, now_ms, K_GENERIC_DEDUPE_MS) {
                                last_generic_wechat = Some(now_ms);
                                crate::logline!("channel generic app=微信 reason=uia-unreadable");
                                let _ = out_tx.send(generic_message("微信"));
                            }
                        }
                        for m in msgs {
                            let _ = out_tx.send(from_wechat(m));
                        }
                        }
                    } else {
                        crate::logline!("wechat channel skip reason=not-running");
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if shared.fallback.load(Ordering::Relaxed)
            && shared.island_visible.load(Ordering::Relaxed)
            && last_poll.elapsed() >= Duration::from_millis(K_CHANNEL_POLL_MS)
        {
            last_poll = Instant::now();
            // 轮询兜底：QQ 已通知驱动；微信仍 UIA（不发通用提示，避免无闪动刷屏）。
            if shared.wechat.load(Ordering::Relaxed) && crate::wechat_channel::wechat_running() {
                // v0.7.5：轮询也保持被动；不可读（托盘/最小化读不到）→ 通用提示（30s 去重）。
                let msgs = crate::wechat_channel::on_flash();
                if msgs.is_empty() && !crate::wechat_channel::last_flash_readable() {
                    let now_ms = t_worker.elapsed().as_millis() as u64;
                    if generic_due(last_generic_wechat, now_ms, K_GENERIC_DEDUPE_MS) {
                        last_generic_wechat = Some(now_ms);
                        crate::logline!("channel generic app=微信 reason=uia-unreadable (poll)");
                        let _ = out_tx.send(generic_message("微信"));
                    }
                }
                for m in msgs {
                    let _ = out_tx.send(from_wechat(m));
                }
            }
        }
    }
}
// ------------------------------------------------------------------ 去重纯函数（单测）

/// 系统通知与通道消息的合并键：app + title（trim）。
pub fn same_key(app_a: &str, title_a: &str, app_b: &str, title_b: &str) -> bool {
    app_a.trim().eq_ignore_ascii_case(app_b.trim()) && title_a.trim() == title_b.trim()
}

/// ±10s 窗口。
pub fn within_dedupe_window(a_ms: u64, b_ms: u64) -> bool {
    a_ms.abs_diff(b_ms) <= 10_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_dedupe_window_and_marker() {
        assert!(generic_due(None, 1_000, K_GENERIC_DEDUPE_MS));
        assert!(!generic_due(Some(1_000), 30_999, K_GENERIC_DEDUPE_MS));
        assert!(generic_due(Some(1_000), 31_000, K_GENERIC_DEDUPE_MS));
        assert!(is_generic_row_key(K_GENERIC_ROW_KEY));
        assert!(!is_generic_row_key("群:123456"));
        let m = generic_message("QQ");
        assert_eq!(m.title, "QQ");
        assert_eq!(m.row_key, K_GENERIC_ROW_KEY);
        // v0.9.2：正文来自 i18n 表（测试进程默认中文，且无测试会改全局语言）。
        assert_eq!(m.body, crate::i18n::t_in(crate::i18n::Lang::Zh, crate::i18n::K_CHANNEL_GENERIC));
        assert!(m.body.contains("应用窗口已最小化"));
        let wx = generic_message("微信");
        assert_eq!(wx.title, "微信");
        // v0.20.5：微信不可读（托盘/最小化/UIA 空树）时的消息正文固定为「你收到了一条消息。」
        assert_eq!(wx.body, "你收到了一条消息。");
        assert_eq!(
            wx.body,
            crate::i18n::t_in(crate::i18n::Lang::Zh, crate::i18n::K_CHANNEL_GENERIC_WECHAT)
        );
        assert_eq!(
            crate::i18n::t_in(crate::i18n::Lang::En, crate::i18n::K_CHANNEL_GENERIC_WECHAT),
            "You have a new message."
        );
    }

    #[test]
    fn dedupe_key_and_window() {
        assert!(same_key("QQ", " 群A ", "qq", "群A"));
        assert!(!same_key("QQ", "群A", "QQ", "群B"));
        assert!(within_dedupe_window(10_000, 1_000));
        assert!(within_dedupe_window(1_000, 10_000));
        assert!(!within_dedupe_window(12_000, 1_000));
    }

    #[test]
    fn key_match_and_window() {
        assert!(same_key("QQ", " 单机足球1群 ", "qq", "单机足球1群"));
        assert!(!same_key("QQ", "A", "QQ", "B"));
        assert!(!same_key("QQ", "A", "WeChat", "A"));
        assert!(within_dedupe_window(1_000, 11_000));
        assert!(!within_dedupe_window(1_000, 11_001));
        assert!(!within_dedupe_window(11_001, 1_000));
    }

    #[test]
    fn defaults_all_on() {
        let s = ChannelSettings::default();
        assert!(s.qq_enabled && s.wechat_enabled && s.poll_fallback && s.any_enabled());
    }
}
