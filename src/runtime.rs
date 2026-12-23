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

enum ConnectOutcome {
    Finished(Result<Outbound, VpnError>),
    Cancelled(Cancel),
}

async fn controller(
    mut rx: UnboundedReceiver<UiCommand>,
    shared: SharedHandle,
    mut rules: Vec<Rule>,
) {
    let mut active: Option<Active> = None;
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
                    teardown(&mut active, &shared).await;
                    shared.set_status(ConnStatus::Connecting);

                    let mut backend: Box<dyn VpnBackend> = match make_backend(request.profile.backend) {
                        Ok(backend) => backend,
                        Err(err) => {
                            shared.error(format!("連線失敗：{err}"));
                            shared.set_status(ConnStatus::Failed(err.to_string()));
                            continue;
                        }
                    };
                    shared.info(format!("開始連線（後端：{}）", backend.name()));

                    // 連線期間仍要能回應「中斷連線」與視窗關閉。
                    let outcome: ConnectOutcome = tokio::select! {
                        result = backend.connect(&request, &shared) => ConnectOutcome::Finished(result),
                        cancel = wait_cancel(&mut rx, &mut rules) => ConnectOutcome::Cancelled(cancel),
                    };

                    match outcome {
                        ConnectOutcome::Finished(Ok(outbound)) => {
                            shared.info(format!("已連線：{}，VPN IP {}", outbound.label(), outbound.ip()));
                            shared.set_status(ConnStatus::Connected {
                                ip: outbound.ip(),
                                interface: outbound.label(),
                            });
                            let listeners: ListenerSet = ListenerSet::start(&rules, &outbound, &shared).await;
                            active = Some(Active { backend, outbound, listeners });
                        }
                        ConnectOutcome::Finished(Err(err)) => {
                            let _ = backend.disconnect(&shared).await;
                            shared.error(format!("連線失敗：{err}"));
                            shared.set_status(ConnStatus::Failed(err.to_string()));
                        }
                        ConnectOutcome::Cancelled(cancel) => {
                            let _ = backend.disconnect(&shared).await;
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
                if lost {
                    shared.warn("偵測到 VPN 連線已中斷，停止所有轉發");
                    teardown(&mut active, &shared).await;
                    shared.set_status(ConnStatus::Failed("VPN 連線已中斷".to_owned()));
                }
            }
        }
    }
}

/// 連線進行中時等待取消指令；期間收到的規則異動先記下來。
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
