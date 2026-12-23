//! eframe（主執行緒）與 tokio（背景執行緒）之間的橋接。
//!
//! - UI → 背景：`UiCommand` 經 `tokio::sync::mpsc` 無界通道送出（`send` 不會阻塞 UI）。
//! - 背景 → UI：寫入 `Shared`（`Arc<Mutex<AppState>>`）並呼叫 `ctx.request_repaint()`。

use std::thread::JoinHandle;
use std::time::Duration;

use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use crate::config::Rule;
use crate::interface_proxy::{interface_present, Outbound};
use crate::listener::ListenerSet;
use crate::state::{ConnStatus, SharedHandle};
use crate::vpn_manager::{make_backend, ConnectRequest, VpnBackend, VpnError};

const HEALTH_INTERVAL: Duration = Duration::from_secs(5);
/// 斷線後每次重新連線前的等待時間；陣列長度就是最多重試的次數。
const RECONNECT_DELAYS: [Duration; 4] = [
    Duration::from_secs(3),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

pub enum UiCommand {
    Connect(Box<ConnectRequest>),
    Disconnect,
    /// 規則有異動：已連線時立即重啟所有監聽。
    ApplyRules(Vec<Rule>),
    Shutdown,
}

/// 背景執行緒的控制代碼，由 `VpnApp` 持有。
pub struct BackendHandle {
    tx: UnboundedSender<UiCommand>,
    thread: Option<JoinHandle<()>>,
}

impl BackendHandle {
    /// 啟動獨立的背景執行緒，在其中建立 tokio Runtime 並執行控制迴圈。
    pub fn spawn(shared: SharedHandle, rules: Vec<Rule>) -> std::io::Result<Self> {
        let (tx, rx) = unbounded_channel::<UiCommand>();
        let runtime: tokio::runtime::Runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("rustvpn-net")
            .build()?;
        let thread: JoinHandle<()> = std::thread::Builder::new()
            .name("rustvpn-controller".to_owned())
            .spawn(move || runtime.block_on(controller(rx, shared, rules)))?;
        Ok(Self {
            tx,
            thread: Some(thread),
        })
    }

    /// 指令通道的另一個送端（給系統匣選單這類 UI 以外的來源使用）。
    pub fn sender(&self) -> UnboundedSender<UiCommand> {
        self.tx.clone()
    }

    pub fn send(&self, command: UiCommand) {
        // 背景執行緒已結束時送不出去，此時沒有可處理的對象，忽略即可。
        let _ = self.tx.send(command);
    }

    /// 通知背景端收尾並等待它結束：終止 VPN 子程序、釋放所有監聽中的 Socket。
    pub fn shutdown(&mut self) {
        let _ = self.tx.send(UiCommand::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for BackendHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 一條已建立的 VPN 工作階段。
struct Active {
    backend: Box<dyn VpnBackend>,
    outbound: Outbound,
    listeners: ListenerSet,
}

enum Cancel {
    Disconnect,
    Shutdown,
}

/// 一次連線嘗試的結果。
enum Established {
    Connected(Active),
    Failed(VpnError),
    Cancelled(Cancel),
}

/// 自動重連的結果。
enum Reconnected {
    Connected(Active),
    GaveUp(String),
    Cancelled(Cancel),
}

async fn controller(
    mut rx: UnboundedReceiver<UiCommand>,
    shared: SharedHandle,
    mut rules: Vec<Rule>,
) {
    let mut active: Option<Active> = None;
    // 目前這條連線所用的請求（含密碼，只在記憶體）；斷線自動重連時重用。
    // 使用者主動中斷或連線失敗時清除。
    let mut last_request: Option<Box<ConnectRequest>> = None;
    let mut health: tokio::time::Interval = tokio::time::interval(HEALTH_INTERVAL);
    health.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            command = rx.recv() => match command {
                None | Some(UiCommand::Shutdown) => {
                    teardown(&mut active, &shared).await;
                    break;
                }
                Some(UiCommand::Disconnect) => {
                    last_request = None;
                    teardown(&mut active, &shared).await;
                    shared.set_status(ConnStatus::Disconnected);
                }
                Some(UiCommand::ApplyRules(new_rules)) => {
                    rules = new_rules;
                    if let Some(session) = active.as_mut() {
                        session.listeners.stop(&shared).await;
                        session.listeners = ListenerSet::start(&rules, &session.outbound, &shared).await;
                    }
                }
                Some(UiCommand::Connect(request)) => {
                    last_request = None;
                    teardown(&mut active, &shared).await;
                    shared.set_status(ConnStatus::Connecting);
                    match establish(&request, &mut rx, &mut rules, &shared).await {
                        Established::Connected(session) => {
                            active = Some(session);
                            last_request = Some(request);
                        }
                        Established::Failed(err) => {
                            shared.error(format!("連線失敗：{err}"));
                            shared.set_status(ConnStatus::Failed(err.to_string()));
                        }
                        Established::Cancelled(cancel) => {
                            shared.info("已取消連線");
                            shared.set_status(ConnStatus::Disconnected);
                            if matches!(cancel, Cancel::Shutdown) {
                                break;
                            }
                        }
                    }
                }
            },
            _ = health.tick() => {
                let lost: bool = match active.as_mut() {
                    Some(session) => {
                        let present: bool = match &session.outbound {
                            Outbound::Interface(iface) => interface_present(iface),
                            Outbound::Tunnel(_) => true,
                        };
                        !present || !session.backend.is_alive()
                    }
                    None => false,
                };
                if !lost {
                    continue;
                }
                shared.warn("偵測到 VPN 連線已中斷，停止所有轉發");
                teardown(&mut active, &shared).await;

                match last_request.take() {
                    Some(request) if request.profile.auto_reconnect => {
                        match reconnect(&request, &mut rx, &mut rules, &shared).await {
                            Reconnected::Connected(session) => {
                                active = Some(session);
                                last_request = Some(request);
                            }
                            Reconnected::GaveUp(reason) => {
                                shared.error(reason.clone());
                                shared.set_status(ConnStatus::Failed(reason));
                            }
                            Reconnected::Cancelled(Cancel::Disconnect) => {
                                shared.info("已取消重新連線");
                                shared.set_status(ConnStatus::Disconnected);
                            }
                            Reconnected::Cancelled(Cancel::Shutdown) => break,
                        }
                    }
                    _ => shared.set_status(ConnStatus::Failed("VPN 連線已中斷".to_owned())),
                }
            }
        }
    }
}

/// 進行一次連線嘗試。成功時啟動所有監聽並把狀態設為已連線；
/// 失敗或被取消時負責清理後端，狀態交由呼叫端決定。
async fn establish(
    request: &ConnectRequest,
    rx: &mut UnboundedReceiver<UiCommand>,
    rules: &mut Vec<Rule>,
    shared: &SharedHandle,
) -> Established {
    let mut backend: Box<dyn VpnBackend> = match make_backend(request.profile.backend) {
        Ok(backend) => backend,
        Err(err) => return Established::Failed(err),
    };
    shared.info(format!("開始連線（後端：{}）", backend.name()));

    // 連線期間仍要能回應「中斷連線」與視窗關閉。
    let outcome: Result<Result<Outbound, VpnError>, Cancel> = tokio::select! {
        result = backend.connect(request, shared) => Ok(result),
        cancel = wait_cancel(rx, rules) => Err(cancel),
    };
    match outcome {
        Ok(Ok(outbound)) => {
            shared.info(format!(
                "已連線：{}，VPN IP {}",
                outbound.label(),
                outbound.ip()
            ));
            shared.set_status(ConnStatus::Connected {
                ip: outbound.ip(),
                interface: outbound.label(),
            });
            let listeners: ListenerSet = ListenerSet::start(rules, &outbound, shared).await;
            Established::Connected(Active {
                backend,
                outbound,
                listeners,
            })
        }
        Ok(Err(err)) => {
            let _ = backend.disconnect(shared).await;
            Established::Failed(err)
        }
        Err(cancel) => {
            let _ = backend.disconnect(shared).await;
            Established::Cancelled(cancel)
        }
    }
}

/// 斷線後自動重新連線：依 `RECONNECT_DELAYS` 逐次等待後重試。
///
/// 帳密錯誤、IP 被封鎖這類「重試也不會成功」的失敗會立刻放棄——
/// 反覆送出錯誤的帳密只會讓伺服器封鎖這個 IP。
async fn reconnect(
    request: &ConnectRequest,
    rx: &mut UnboundedReceiver<UiCommand>,
    rules: &mut Vec<Rule>,
    shared: &SharedHandle,
) -> Reconnected {
    let max: u32 = RECONNECT_DELAYS.len() as u32;
    for (index, delay) in RECONNECT_DELAYS.iter().enumerate() {
        let attempt: u32 = index as u32 + 1;
        shared.set_status(ConnStatus::Reconnecting { attempt, max });
        shared.info(format!(
            "{} 秒後自動重新連線（第 {attempt}/{max} 次）",
            delay.as_secs()
        ));
        tokio::select! {
            _ = tokio::time::sleep(*delay) => {}
            cancel = wait_cancel(rx, rules) => return Reconnected::Cancelled(cancel),
        }
        match establish(request, rx, rules, shared).await {
            Established::Connected(session) => {
                shared.info(format!("第 {attempt} 次重新連線成功"));
                return Reconnected::Connected(session);
            }
            Established::Cancelled(cancel) => return Reconnected::Cancelled(cancel),
            Established::Failed(err) if !err.is_retryable() => {
                return Reconnected::GaveUp(format!("重新連線失敗，不再重試：{err}"));
            }
            Established::Failed(err) => {
                shared.warn(format!("第 {attempt}/{max} 次重新連線失敗：{err}"));
            }
        }
    }
    Reconnected::GaveUp(format!("VPN 連線已中斷，重試 {max} 次仍無法重新連線"))
}

/// 連線或等待重連期間等待取消指令；期間收到的規則異動先記下來。
async fn wait_cancel(rx: &mut UnboundedReceiver<UiCommand>, rules: &mut Vec<Rule>) -> Cancel {
    loop {
        match rx.recv().await {
            None | Some(UiCommand::Shutdown) => return Cancel::Shutdown,
            Some(UiCommand::Disconnect) => return Cancel::Disconnect,
            Some(UiCommand::ApplyRules(new_rules)) => *rules = new_rules,
            // 連線中重複按下「連線」：忽略，防止重複送出。
            Some(UiCommand::Connect(_)) => {}
        }
    }
}

/// 釋放所有監聽中的 Socket 並終止底層 VPN 子程序。
async fn teardown(active: &mut Option<Active>, shared: &SharedHandle) {
    if let Some(mut session) = active.take() {
        session.listeners.stop(shared).await;
        if let Err(err) = session.backend.disconnect(shared).await {
            shared.warn(format!("中斷 VPN 時發生問題：{err}"));
        }
        shared.info("已中斷連線，所有轉發已停止");
    }
}
