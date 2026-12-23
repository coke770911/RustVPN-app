//! UI 執行緒與 tokio 背景執行緒共用的狀態。
//!
//! 背景端每次更新狀態或寫 Log 後都會呼叫 `ctx.request_repaint()`，讓 egui 立即重繪。

use std::collections::{HashMap, VecDeque};
use std::net::Ipv4Addr;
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

pub struct AppState {
    pub status: ConnStatus,
    pub logs: VecDeque<LogLine>,
    /// 規則 id → 監聽狀態；沒有項目代表未啟動。
    pub listeners: HashMap<u64, ListenerStatus>,
    /// VPN 通道最近一次量到的來回延遲（毫秒）；沒有量測值時為 `None`。
    pub latency_ms: Option<u32>,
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
