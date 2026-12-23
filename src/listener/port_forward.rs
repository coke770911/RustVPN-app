//! 第一階段：Local Port Forwarder（例如 `127.0.0.1:13389` → 目標 `:3389`）。

use std::io;
use std::net::SocketAddrV4;

use tokio::net::TcpListener;

use crate::interface_proxy::{resolve_ipv4, Outbound, OutboundStream};
use std::sync::Arc;

use crate::state::{SharedHandle, Traffic};

pub async fn run(
    listener: TcpListener,
    target_host: String,
    target_port: u16,
    outbound: Outbound,
    shared: SharedHandle,
    label: String,
    traffic: Arc<Traffic>,
) {
    let log: SharedHandle = shared.clone();
    let tag: String = label.clone();
    super::accept_loop(listener, shared, label, move |inbound, peer| {
        let target_host: String = target_host.clone();
        let outbound: Outbound = outbound.clone();
        let log: SharedHandle = log.clone();
        let tag: String = tag.clone();
        let traffic: Arc<Traffic> = Arc::clone(&traffic);
        async move {
            let dest: SocketAddrV4 = resolve_ipv4(&target_host, target_port).await?;
            let stream: OutboundStream = outbound.connect(dest).await.map_err(|err| {
                io::Error::new(err.kind(), format!("經 VPN 連線 {dest} 失敗：{err}"))
            })?;
            log.info(format!("[{tag}] {peer} ⇄ {dest}"));
            // 連線被對方重設屬於正常結束方式，不當成錯誤回報。
            let _ = stream.relay(inbound, &traffic).await;
            Ok(())
        }
    })
    .await;
}
