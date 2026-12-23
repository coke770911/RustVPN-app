//! 可擴充的流量轉發層。
//!
//! - 第一階段 `port_forward`：本地 Port → 經 VPN 網卡 → 固定目標。
//!   目標埠為 21 時改用 `ftp`，另外處理被動模式的資料連線。
//! - 第二階段 `socks5`：本地 SOCKS5 Proxy，目標由用戶端指定。
//! - 第三階段 `process`：依應用程式自動分流（預留 `ProcessInterceptor` Trait）。

pub mod ftp;
pub mod port_forward;
pub mod process;
pub mod socks5;

use std::future::Future;
use std::io;
use std::net::SocketAddr;

use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream};

use tokio::task::{JoinHandle, JoinSet};

use crate::config::{Rule, RuleKind};
use crate::interface_proxy::Outbound;
use crate::state::{ListenerStatus, SharedHandle, Traffic};

/// 目前執行中的所有監聽工作。
#[derive(Default)]
pub struct ListenerSet {
    tasks: Vec<JoinHandle<()>>,
}

impl ListenerSet {
    /// 依規則啟動監聽。單一規則失敗（例如 Port 被占用）不影響其他規則。
    pub async fn start(rules: &[Rule], outbound: &Outbound, shared: &SharedHandle) -> Self {
        let mut set: ListenerSet = ListenerSet::default();
        shared.clear_listeners();

        for rule in rules.iter().filter(|rule| rule.enabled) {
            // 每條規則一個流量計數器；重新連線或重啟監聽時沿用同一個，累計值不會歸零。
            let traffic: Arc<Traffic> = shared.traffic_for(rule.id);
            match &rule.kind {
                RuleKind::PortForward {
                    listen_host,
                    listen_port,
                    target_host,
                    target_port,
                    ..
                } => {
                    let Some(listener) = bind(rule, listen_host, *listen_port, shared).await else {
                        continue;
                    };
                    shared.info(format!(
                        "[{}] 轉發 {listen_host}:{listen_port} → {target_host}:{target_port}（經 {}）",
                        rule.name, outbound.ip()
                    ));
                    // FTP 的資料連線另開埠，需要專用的轉發；其餘一律單純轉發。
                    let task: JoinHandle<()> = if *target_port == ftp::FTP_PORT {
                        tokio::spawn(ftp::run(
                            listener,
                            target_host.clone(),
                            *target_port,
                            outbound.clone(),
                            shared.clone(),
                            rule.name.clone(),
                            traffic,
                        ))
                    } else {
                        tokio::spawn(port_forward::run(
                            listener,
                            target_host.clone(),
                            *target_port,
                            outbound.clone(),
                            shared.clone(),
                            rule.name.clone(),
                            traffic,
                        ))
                    };
                    set.tasks.push(task);
                }
                RuleKind::Socks5Proxy {
                    listen_host,
                    listen_port,
                } => {
                    let Some(listener) = bind(rule, listen_host, *listen_port, shared).await else {
                        continue;
                    };
                    shared.info(format!(
                        "[{}] SOCKS5 Proxy 監聽 {listen_host}:{listen_port}（經 {}）",
                        rule.name,
                        outbound.ip()
                    ));
                    set.tasks.push(tokio::spawn(socks5::run(
                        listener,
                        outbound.clone(),
                        shared.clone(),
                        rule.name.clone(),
                        traffic,
                    )));
                }
                RuleKind::ProcessRule { .. } => {
                    let interceptor: Box<dyn process::ProcessInterceptor> =
                        process::default_interceptor();
                    if let Err(reason) = interceptor.install(rule, outbound) {
                        shared.warn(format!("[{}] process_rule 未生效：{reason}", rule.name));
                        shared.set_listener(rule.id, ListenerStatus::Failed(reason));
                    }
                }
            }
        }
        set
    }

    /// 停止所有監聽並等待工作結束，確保 Socket 確實釋放。
    /// 每個監聽工作擁有自己的連線集合（`JoinSet`），工作被中止時進行中的連線也一併關閉。
    pub async fn stop(&mut self, shared: &SharedHandle) {
        for task in &self.tasks {
            task.abort();
        }
        for task in self.tasks.drain(..) {
            let _ = task.await;
        }
        shared.clear_listeners();
    }
}

async fn bind(rule: &Rule, host: &str, port: u16, shared: &SharedHandle) -> Option<TcpListener> {
    match TcpListener::bind((host, port)).await {
        Ok(listener) => {
            shared.set_listener(rule.id, ListenerStatus::Listening);
            Some(listener)
        }
        Err(err) => {
            shared.error(format!("[{}] 無法監聽 {host}:{port}：{err}", rule.name));
            shared.set_listener(rule.id, ListenerStatus::Failed(err.to_string()));
            None
        }
    }
}

/// 共用的接受連線迴圈：每條連線交給 `handler` 處理，並放進本工作擁有的 `JoinSet`。
pub(crate) async fn accept_loop<F, Fut>(
    listener: TcpListener,
    shared: SharedHandle,
    label: String,
    handler: F,
) where
    F: Fn(TcpStream, SocketAddr) -> Fut,
    Fut: Future<Output = io::Result<()>> + Send + 'static,
{
    let mut connections: JoinSet<()> = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => {
                    let work: Fut = handler(stream, peer);
                    let shared: SharedHandle = shared.clone();
                    let label: String = label.clone();
                    connections.spawn(async move {
                        if let Err(err) = work.await {
                            shared.warn(format!("[{label}] {peer}：{err}"));
                        }
                    });
                }
                Err(err) => {
                    shared.warn(format!("[{label}] 接受連線失敗：{err}"));
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
            },
            // 回收已結束的連線工作，避免集合無限成長。
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;
    use crate::interface_proxy::VpnInterface;
    use crate::state::Shared;

    /// 以 loopback 充當「VPN 網卡」，驗證來源位址綁定與雙向轉發。
    fn loopback() -> Outbound {
        Outbound::Interface(VpnInterface {
            name: "lo".to_owned(),
            ip: Ipv4Addr::LOCALHOST,
            index: None,
        })
    }

    /// 啟動一個回聲伺服器，回傳它的位址。
    async fn echo_server() -> SocketAddr {
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let (mut reader, mut writer) = stream.split();
                    let _ = tokio::io::copy(&mut reader, &mut writer).await;
                });
            }
        });
        addr
    }

    async fn assert_echo(stream: &mut TcpStream) {
        stream.write_all(b"hello vpn").await.unwrap();
        let mut reply: [u8; 9] = [0; 9];
        stream.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"hello vpn");
    }

    #[tokio::test]
    async fn port_forward_relays_both_directions() {
        let echo: SocketAddr = echo_server().await;
        let shared: SharedHandle = Shared::new(eframe::egui::Context::default());
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local: SocketAddr = listener.local_addr().unwrap();
        let traffic: Arc<Traffic> = Arc::new(Traffic::default());
        let task = tokio::spawn(port_forward::run(
            listener,
            "127.0.0.1".to_owned(),
            echo.port(),
            loopback(),
            shared,
            "test".to_owned(),
            Arc::clone(&traffic),
        ));

        let mut client: TcpStream = TcpStream::connect(local).await.unwrap();
        assert_echo(&mut client).await;
        // "hello vpn" 來回各 9 個位元組。
        assert_eq!(traffic.snapshot(), (9, 9));

        // 中止監聽工作後，Port 必須立即釋放（可重新綁定）。
        task.abort();
        let _ = task.await;
        TcpListener::bind(local).await.expect("監聽 Port 應已釋放");
    }

    #[tokio::test]
    async fn socks5_connects_to_ipv4_and_domain_targets() {
        let echo: SocketAddr = echo_server().await;
        let shared: SharedHandle = Shared::new(eframe::egui::Context::default());
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy: SocketAddr = listener.local_addr().unwrap();
        tokio::spawn(socks5::run(
            listener,
            loopback(),
            shared,
            "test".to_owned(),
            Arc::new(Traffic::default()),
        ));

        let port: [u8; 2] = echo.port().to_be_bytes();
        let ipv4_request: Vec<u8> = vec![5, 1, 0, 1, 127, 0, 0, 1, port[0], port[1]];
        let mut domain_request: Vec<u8> = vec![5, 1, 0, 3, 9];
        domain_request.extend_from_slice(b"localhost");
        domain_request.extend_from_slice(&port);

        for request in [ipv4_request, domain_request] {
            let mut client: TcpStream = TcpStream::connect(proxy).await.unwrap();
            client.write_all(&[5, 1, 0]).await.unwrap();
            let mut method: [u8; 2] = [0; 2];
            client.read_exact(&mut method).await.unwrap();
            assert_eq!(method, [5, 0]);

            client.write_all(&request).await.unwrap();
            let mut reply: [u8; 10] = [0; 10];
            client.read_exact(&mut reply).await.unwrap();
            assert_eq!(reply[1], 0, "SOCKS5 應回覆成功");
            assert_echo(&mut client).await;
        }
    }

    #[tokio::test]
    async fn socks5_rejects_unsupported_command() {
        let shared: SharedHandle = Shared::new(eframe::egui::Context::default());
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy: SocketAddr = listener.local_addr().unwrap();
        tokio::spawn(socks5::run(
            listener,
            loopback(),
            shared,
            "test".to_owned(),
            Arc::new(Traffic::default()),
        ));

        let mut client: TcpStream = TcpStream::connect(proxy).await.unwrap();
        client.write_all(&[5, 1, 0]).await.unwrap();
        let mut method: [u8; 2] = [0; 2];
        client.read_exact(&mut method).await.unwrap();
        // CMD = 0x03（UDP ASSOCIATE）不支援
        client
            .write_all(&[5, 3, 0, 1, 127, 0, 0, 1, 0, 80])
            .await
            .unwrap();
        let mut reply: [u8; 10] = [0; 10];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply[1], 7);
    }
}
