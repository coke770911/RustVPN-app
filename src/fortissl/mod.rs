//! 內建的 FortiGate SSL VPN 後端（全平台，不需要系統管理員權限）。
//!
//! 流程：
//! 1. HTTPS 登入（`/remote/logincheck`）取得工作階段 Cookie。
//! 2. 另開一條 TLS 連線，要求 `/remote/sslvpn-tunnel`，之後這條連線上跑 PPP。
//! 3. PPP 協商（LCP → IPCP）取得伺服器分配的內網位址。
//! 4. 通道內的 IP 封包交給使用者空間的 TCP/IP 堆疊（`netstack.rs`）處理。
//!
//! 因為沒有虛擬網卡，系統路由表與 DNS 完全不受影響：整台電腦的流量照舊走 ISP，
//! 只有經由本工具 port_forward / socks5_proxy 的連線會進入通道。

mod http;
pub mod netstack;
mod ppp;

use std::net::Ipv4Addr;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use self::http::{Gateway, Tls, TunnelConfig};
use self::netstack::NetstackHandle;
use self::ppp::{Ppp, PppEvent};
use crate::config::VpnProfile;
use crate::interface_proxy::Outbound;
use crate::state::SharedHandle;
use crate::vpn_manager::{ConnectRequest, VpnBackend, VpnError};

const NEGOTIATION_TIMEOUT: Duration = Duration::from_secs(30);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
/// 延遲連續這麼多次超過上限，才判定連線異常（避免單次抖動就斷線）。
const SLOW_SAMPLES_LIMIT: u32 = 3;
/// 這麼久沒收到任何封包（含 Echo-Reply）就判定通道已斷。
const DEAD_PEER_TIMEOUT: Duration = Duration::from_secs(30);
const PACKET_QUEUE: usize = 512;

struct Session {
    gateway: Gateway,
    cookies: String,
    tunnel: JoinHandle<()>,
    stack: Option<JoinHandle<()>>,
}

#[derive(Default)]
pub struct FortiSslBackend {
    session: Option<Session>,
}

struct TunnelUp {
    ip: Ipv4Addr,
    dns: Vec<Ipv4Addr>,
}

#[async_trait]
impl VpnBackend for FortiSslBackend {
    fn name(&self) -> &'static str {
        "內建 FortiGate SSL VPN"
    }

    async fn connect(
        &mut self,
        request: &ConnectRequest,
        shared: &SharedHandle,
    ) -> Result<Outbound, VpnError> {
        let profile: &VpnProfile = &request.profile;
        if profile.server_host.is_empty() {
            return Err(VpnError::InvalidConfig("請輸入 VPN Server 位址"));
        }
        let gateway: Gateway = Gateway {
            host: profile.server_host.clone(),
            port: profile.server_port,
            pinned_sha256: http::parse_fingerprint(&profile.trusted_cert_sha256)?,
        };

        shared.info(format!("登入 {}:{} …", gateway.host, gateway.port));
        let cookies: String = http::login(
            &gateway,
            &profile.username,
            &request.password,
            profile.realm.trim(),
        )
        .await?;
        shared.info("認證成功，向伺服器要求通道設定");

        let config: TunnelConfig = http::fetch_config(&gateway, &cookies).await;
        if let Some(address) = &config.assigned_ip {
            shared.info(format!("伺服器預計分配的位址：{address}"));
        }
        if !config.split_routes.is_empty() {
            shared.info(format!(
                "伺服器公告的內網網段（僅供參考，本工具不會寫入路由表）：{}",
                config.split_routes.join("、")
            ));
        }

        let tls: Tls = match http::open_tunnel(&gateway, &cookies).await {
            Ok(tls) => tls,
            Err(err) => {
                http::logout(&gateway, &cookies).await;
                return Err(err);
            }
        };

        // 通道 ⇄ 網路堆疊之間的兩個 IP 封包佇列。
        let (to_stack, stack_inbound) = mpsc::channel::<Vec<u8>>(PACKET_QUEUE);
        let (stack_outbound, from_stack) = mpsc::channel::<Vec<u8>>(PACKET_QUEUE);
        let (up_tx, up_rx) = oneshot::channel::<Result<TunnelUp, String>>();

        // 先把工作階段存進 self：連線被使用者取消時，disconnect() 才清得到。
        let session: &mut Session = self.session.insert(Session {
            gateway,
            cookies,
            tunnel: tokio::spawn(run_tunnel(
                tls,
                up_tx,
                to_stack,
                from_stack,
                shared.clone(),
                profile.latency_limit_ms,
            )),
            stack: None,
        });

        shared.info("通道已開啟，進行 PPP 協商 …");
        let up: TunnelUp = match tokio::time::timeout(NEGOTIATION_TIMEOUT, up_rx).await {
            Ok(Ok(Ok(up))) => up,
            Ok(Ok(Err(reason))) => return Err(VpnError::Backend(reason)),
            Ok(Err(_)) => return Err(VpnError::Backend("通道工作意外結束".to_owned())),
            Err(_) => return Err(VpnError::Backend("PPP 協商逾時".to_owned())),
        };
        if !up.dns.is_empty() {
            let servers: Vec<String> = up.dns.iter().map(Ipv4Addr::to_string).collect();
            shared.info(format!(
                "伺服器提供的內網 DNS：{}（目前網域名稱仍由系統 DNS 解析，規則目標請填 IP）",
                servers.join("、")
            ));
        }

        let (handle, task): (NetstackHandle, _) =
            netstack::create(up.ip, stack_inbound, stack_outbound);
        session.stack = Some(tokio::spawn(task));
        Ok(Outbound::Tunnel(handle))
    }

    async fn disconnect(&mut self, shared: &SharedHandle) -> Result<(), VpnError> {
        let Some(mut session) = self.session.take() else {
            return Ok(());
        };
        // 停掉網路堆疊 → 通道工作發現佇列關閉 → 送出 PPP Terminate 後自行結束。
        if let Some(stack) = session.stack.take() {
            stack.abort();
            let _ = stack.await;
        }
        if tokio::time::timeout(Duration::from_secs(2), &mut session.tunnel)
            .await
            .is_err()
        {
            session.tunnel.abort();
        }
        shared.info("登出 VPN 工作階段");
        http::logout(&session.gateway, &session.cookies).await;
        Ok(())
    }

    fn is_alive(&mut self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| !session.tunnel.is_finished())
    }
}

/// 通道結束的原因。
enum TunnelEnd {
    /// 本機主動結束（中斷連線、取消）。
    Local,
    Remote(String),
}

async fn run_tunnel(
    tls: Tls,
    up_tx: oneshot::Sender<Result<TunnelUp, String>>,
    to_stack: mpsc::Sender<Vec<u8>>,
    from_stack: mpsc::Receiver<Vec<u8>>,
    shared: SharedHandle,
    latency_limit_ms: u32,
) {
    let (reader, mut writer) = tokio::io::split(tls);
    // 讀取放在獨立工作：read_exact 不是 cancel-safe，不能直接放進 select!。
    let (frame_tx, frames) = mpsc::channel::<Result<Vec<u8>, String>>(PACKET_QUEUE);
    let reader_task: JoinHandle<()> = tokio::spawn(read_frames(reader, frame_tx));

    let mut up_tx: Option<oneshot::Sender<Result<TunnelUp, String>>> = Some(up_tx);
    let end: TunnelEnd = drive(
        &mut writer,
        frames,
        &mut up_tx,
        to_stack,
        from_stack,
        &shared,
        latency_limit_ms,
    )
    .await;
    reader_task.abort();
    let _ = writer.shutdown().await;

    match (up_tx.take(), end) {
        // 協商階段就失敗：把原因回報給 connect()。
        (Some(pending), TunnelEnd::Remote(reason)) => {
            let _ = pending.send(Err(reason));
        }
        (Some(_), TunnelEnd::Local) | (None, TunnelEnd::Local) => {}
        (None, TunnelEnd::Remote(reason)) => shared.warn(format!("VPN 通道已中斷：{reason}")),
    }
}

/// 通道主迴圈：PPP 狀態機、保活，以及通道 ⇄ 網路堆疊的封包搬運。
async fn drive(
    writer: &mut WriteHalf<Tls>,
    mut frames: mpsc::Receiver<Result<Vec<u8>, String>>,
    up_tx: &mut Option<oneshot::Sender<Result<TunnelUp, String>>>,
    to_stack: mpsc::Sender<Vec<u8>>,
    mut from_stack: mpsc::Receiver<Vec<u8>>,
    shared: &SharedHandle,
    latency_limit_ms: u32,
) -> TunnelEnd {
    let io_failed = |err: std::io::Error| TunnelEnd::Remote(format!("通道寫入失敗：{err}"));

    let mut ppp: Ppp = Ppp::new(netstack::random_u32());
    let first: Vec<u8> = ppp.start();
    if let Err(err) = write_frame(writer, &first).await {
        return io_failed(err);
    }

    let mut last_received: tokio::time::Instant = tokio::time::Instant::now();
    let mut keepalive: tokio::time::Interval = tokio::time::interval(KEEPALIVE_INTERVAL);
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // 延遲量測：記下最近一次 Echo-Request 的 Identifier 與送出時間，收到對應的 Echo-Reply 時計算來回時間。
    let mut pending_echo: Option<(u8, tokio::time::Instant)> = None;
    let mut latency: LatencyJudge = LatencyJudge::new(latency_limit_ms);

    loop {
        tokio::select! {
            frame = frames.recv() => {
                let packet: Vec<u8> = match frame {
                    Some(Ok(packet)) => packet,
                    Some(Err(reason)) => return TunnelEnd::Remote(reason),
                    None => return TunnelEnd::Remote("伺服器關閉了連線".to_owned()),
                };
                last_received = tokio::time::Instant::now();
                for event in ppp.handle(&packet) {
                    match event {
                        PppEvent::Send(reply) => {
                            if let Err(err) = write_frame(writer, &reply).await {
                                return io_failed(err);
                            }
                        }
                        PppEvent::Up { ip, dns } => {
                            if let Some(pending) = up_tx.take() {
                                let _ = pending.send(Ok(TunnelUp { ip, dns }));
                            }
                        }
                        PppEvent::IpPacket(ip_packet) => {
                            // 堆疊來不及處理時丟棄封包（TCP 會重傳）；堆疊已結束則收尾。
                            if let Err(mpsc::error::TrySendError::Closed(_)) = to_stack.try_send(ip_packet) {
                                let _ = write_frame(writer, &ppp.terminate_request()).await;
                                return TunnelEnd::Local;
                            }
                        }
                        PppEvent::EchoReply { id } => {
                            if let Some((_, sent_at)) = pending_echo.take_if(|(expected, _)| *expected == id) {
                                let elapsed_ms: u32 = sent_at.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
                                shared.set_latency(elapsed_ms);
                                if let Some(reason) = latency.record(elapsed_ms) {
                                    return TunnelEnd::Remote(reason);
                                }
                            }
                        }
                        PppEvent::Terminated(reason) => return TunnelEnd::Remote(reason),
                    }
                }
            }
            packet = from_stack.recv() => match packet {
                Some(ip_packet) => {
                    if ppp.is_up() {
                        if let Err(err) = write_frame(writer, &ppp::wrap_ip(&ip_packet)).await {
                            return io_failed(err);
                        }
                    }
                }
                // 送端被丟棄 = 本機要求結束（中斷連線或取消連線）。
                None => {
                    let _ = write_frame(writer, &ppp.terminate_request()).await;
                    return TunnelEnd::Local;
                }
            },
            _ = keepalive.tick() => {
                if last_received.elapsed() > DEAD_PEER_TIMEOUT {
                    return TunnelEnd::Remote("伺服器沒有回應（保活逾時）".to_owned());
                }
                // Echo 只在 PPP 建立後才有意義。
                if !ppp.is_up() {
                    continue;
                }
                // 上一個 Echo 到現在都沒回覆：延遲至少是一個保活週期，同樣計入判斷。
                if let Some((_, sent_at)) = pending_echo.take() {
                    let elapsed_ms: u32 = sent_at.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
                    shared.set_latency(elapsed_ms);
                    if let Some(reason) = latency.record(elapsed_ms) {
                        return TunnelEnd::Remote(reason);
                    }
                }
                let echo: Vec<u8> = ppp.echo_request();
                pending_echo = echo.get(3).map(|id| (*id, tokio::time::Instant::now()));
                if let Err(err) = write_frame(writer, &echo).await {
                    return io_failed(err);
                }
            }
        }
    }
}

/// 延遲判斷：連續多次量測超過上限才視為連線異常。
struct LatencyJudge {
    /// 上限（毫秒）；0 代表不判斷。
    limit_ms: u32,
    slow_samples: u32,
}

impl LatencyJudge {
    fn new(limit_ms: u32) -> Self {
        Self {
            limit_ms,
            slow_samples: 0,
        }
    }

    /// 記錄一次量測。回傳 `Some(原因)` 代表應該中斷連線。
    fn record(&mut self, latency_ms: u32) -> Option<String> {
        if self.limit_ms == 0 || latency_ms <= self.limit_ms {
            self.slow_samples = 0;
            return None;
        }
        self.slow_samples += 1;
        (self.slow_samples >= SLOW_SAMPLES_LIMIT).then(|| {
            format!(
                "延遲連續 {SLOW_SAMPLES_LIMIT} 次超過上限（最近一次 {latency_ms} ms，上限 {} ms）",
                self.limit_ms
            )
        })
    }
}

async fn write_frame(writer: &mut WriteHalf<Tls>, ppp_packet: &[u8]) -> std::io::Result<()> {
    writer.write_all(&ppp::encode_frame(ppp_packet)).await?;
    writer.flush().await
}

/// 持續從 TLS 連線讀出 PPP 框架。
async fn read_frames(mut reader: ReadHalf<Tls>, frames: mpsc::Sender<Result<Vec<u8>, String>>) {
    let mut first: bool = true;
    loop {
        let mut header: [u8; ppp::FRAME_HEADER_LEN] = [0; ppp::FRAME_HEADER_LEN];
        if let Err(err) = reader.read_exact(&mut header).await {
            let _ = frames.send(Err(format!("伺服器關閉了連線：{err}"))).await;
            return;
        }
        // 伺服器若回了 HTTP 回應而不是 PPP 框架，代表它拒絕開通道（工作階段無效、未授權通道模式等）。
        if first && header.starts_with(b"HTTP/") {
            let mut rest: [u8; 64] = [0; 64];
            let count: usize = reader.read(&mut rest).await.unwrap_or(0);
            let mut line: Vec<u8> = header.to_vec();
            line.extend_from_slice(&rest[..count]);
            let status: String = String::from_utf8_lossy(&line)
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned();
            let _ = frames
                .send(Err(format!(
                    "伺服器拒絕建立通道（{status}）：此帳號可能未開放通道模式（tunnel mode）"
                )))
                .await;
            return;
        }
        first = false;

        let length: usize = match ppp::parse_frame_header(&header) {
            Ok(length) => length,
            Err(reason) => {
                let _ = frames.send(Err(reason)).await;
                return;
            }
        };
        let mut packet: Vec<u8> = vec![0; length];
        if let Err(err) = reader.read_exact(&mut packet).await {
            let _ = frames.send(Err(format!("伺服器關閉了連線：{err}"))).await;
            return;
        }
        if frames.send(Ok(packet)).await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_judge_needs_consecutive_slow_samples() {
        let mut judge: LatencyJudge = LatencyJudge::new(500);
        assert_eq!(judge.record(800), None);
        assert_eq!(judge.record(900), None);
        // 中間有一次正常就重新計數
        assert_eq!(judge.record(40), None);
        assert_eq!(judge.record(800), None);
        assert_eq!(judge.record(800), None);
        assert!(judge.record(1200).is_some());
    }

    #[test]
    fn latency_judge_disabled_when_limit_is_zero() {
        let mut judge: LatencyJudge = LatencyJudge::new(0);
        for _ in 0..10 {
            assert_eq!(judge.record(60_000), None);
        }
    }
}
