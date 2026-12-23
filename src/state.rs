//! UI 執行緒與 tokio 背景執行緒共用的狀態。
//!
//! 背景端每次更新狀態或寫 Log 後都會呼叫 `ctx.request_repaint()`，讓 egui 立即重繪。

use std::collections::{HashMap, VecDeque};
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use eframe::egui;

const MAX_LOG_LINES: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnStatus {
    Disconnected,
    Connecting,
    /// 斷線後自動重新連線中（第 attempt 次，最多 max 次）。
    Reconnecting {
        attempt: u32,
        max: u32,
    },
    Connected {
        ip: Ipv4Addr,
        interface: String,
    },
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub struct LogLine {
    pub time: String,
    pub level: LogLevel,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenerStatus {
    Listening,
    Failed(String),
}

/// 一條規則累計的流量（位元組）。轉發工作直接以原子操作累加，不需要取得狀態鎖。
#[derive(Debug, Default)]
pub struct Traffic {
    /// 上傳：本機 → VPN。
    up: AtomicU64,
    /// 下載：VPN → 本機。
    down: AtomicU64,
}

impl Traffic {
    pub fn add_up(&self, bytes: usize) {
        self.up.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub fn add_down(&self, bytes: usize) {
        self.down.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// 目前的累計值：（上傳, 下載）。
    pub fn snapshot(&self) -> (u64, u64) {
        (
            self.up.load(Ordering::Relaxed),
            self.down.load(Ordering::Relaxed),
        )
    }

    fn reset(&self) {
        self.up.store(0, Ordering::Relaxed);
        self.down.store(0, Ordering::Relaxed);
    }
}

/// 把位元組數格式化成以 MB 為單位的文字（1 MB = 1024 × 1024 位元組）。
pub fn format_mb(bytes: u64) -> String {
    format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
}

pub struct AppState {
    pub status: ConnStatus,
    pub logs: VecDeque<LogLine>,
    /// 規則 id → 監聽狀態；沒有項目代表未啟動。
    pub listeners: HashMap<u64, ListenerStatus>,
    /// VPN 通道最近一次量到的來回延遲（毫秒）；沒有量測值時為 `None`。
    pub latency_ms: Option<u32>,
    /// 規則 id → 累計流量。程式開啟期間持續累計（重新連線不歸零），可由使用者手動歸零。
    pub traffic: HashMap<u64, Arc<Traffic>>,
}

pub struct Shared {
    state: Mutex<AppState>,
    ctx: egui::Context,
}

pub type SharedHandle = Arc<Shared>;

impl Shared {
    pub fn new(ctx: egui::Context) -> SharedHandle {
        Arc::new(Self {
            state: Mutex::new(AppState {
                status: ConnStatus::Disconnected,
                logs: VecDeque::new(),
                listeners: HashMap::new(),
                latency_ms: None,
                traffic: HashMap::new(),
            }),
            ctx,
        })
    }

    /// 取得狀態鎖。持有鎖的期間不可再呼叫本型別的其他方法（會死結）。
    pub fn lock(&self) -> MutexGuard<'_, AppState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn set_status(&self, status: ConnStatus) {
        {
            let mut state: MutexGuard<'_, AppState> = self.lock();
            // 離開已連線狀態時，舊的延遲量測值就不再有意義。
            if !matches!(status, ConnStatus::Connected { .. }) {
                state.latency_ms = None;
            }
            state.status = status;
        }
        self.ctx.request_repaint();
    }

    pub fn set_latency(&self, latency_ms: u32) {
        self.lock().latency_ms = Some(latency_ms);
        self.ctx.request_repaint();
    }

    /// 取得某條規則的流量計數器（沒有就建立）。
    pub fn traffic_for(&self, rule_id: u64) -> Arc<Traffic> {
        Arc::clone(self.lock().traffic.entry(rule_id).or_default())
    }

    /// 所有規則目前的累計流量：規則 id →（上傳, 下載）。
    pub fn traffic_snapshot(&self) -> HashMap<u64, (u64, u64)> {
        self.lock()
            .traffic
            .iter()
            .map(|(id, traffic)| (*id, traffic.snapshot()))
            .collect()
    }

    /// 把所有流量計數歸零。計數器本身保留，進行中的連線會從零繼續累計。
    pub fn reset_traffic(&self) {
        for traffic in self.lock().traffic.values() {
            traffic.reset();
        }
        self.ctx.request_repaint();
    }

    pub fn set_listener(&self, rule_id: u64, status: ListenerStatus) {
        self.lock().listeners.insert(rule_id, status);
        self.ctx.request_repaint();
    }

    pub fn clear_listeners(&self) {
        self.lock().listeners.clear();
        self.ctx.request_repaint();
    }

    pub fn clear_logs(&self) {
        self.lock().logs.clear();
        self.ctx.request_repaint();
    }

    pub fn info(&self, text: impl Into<String>) {
        self.log(LogLevel::Info, text.into());
    }

    pub fn warn(&self, text: impl Into<String>) {
        self.log(LogLevel::Warn, text.into());
    }

    pub fn error(&self, text: impl Into<String>) {
        self.log(LogLevel::Error, text.into());
    }

    fn log(&self, level: LogLevel, text: String) {
        match level {
            LogLevel::Info => tracing::info!("{text}"),
            LogLevel::Warn => tracing::warn!("{text}"),
            LogLevel::Error => tracing::error!("{text}"),
        }
        let line: LogLine = LogLine {
            time: chrono::Local::now().format("%H:%M:%S").to_string(),
            level,
            text,
        };
        {
            let mut state: MutexGuard<'_, AppState> = self.lock();
            if state.logs.len() >= MAX_LOG_LINES {
                state.logs.pop_front();
            }
            state.logs.push_back(line);
        }
        self.ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_as_megabytes() {
        assert_eq!(format_mb(0), "0.00 MB");
        assert_eq!(format_mb(1024 * 1024), "1.00 MB");
        assert_eq!(format_mb(1_572_864), "1.50 MB");
        assert_eq!(format_mb(5 * 1024 * 1024 * 1024), "5120.00 MB");
    }

    #[test]
    fn traffic_accumulates_per_rule_and_resets() {
        let shared: SharedHandle = Shared::new(egui::Context::default());
        let first: Arc<Traffic> = shared.traffic_for(1);
        first.add_up(100);
        first.add_down(2_000);
        // 同一條規則再取一次，拿到的是同一個計數器。
        shared.traffic_for(1).add_up(1);
        shared.traffic_for(2).add_down(7);

        let snapshot: HashMap<u64, (u64, u64)> = shared.traffic_snapshot();
        assert_eq!(snapshot[&1], (101, 2_000));
        assert_eq!(snapshot[&2], (0, 7));

        shared.reset_traffic();
        assert_eq!(shared.traffic_snapshot()[&1], (0, 0));
        // 歸零後進行中的連線仍累計到同一個計數器。
        first.add_up(5);
        assert_eq!(shared.traffic_snapshot()[&1], (5, 0));
    }
}
