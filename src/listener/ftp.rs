//! FTP 專用的轉發（目標埠為 21 的 `port_forward` 規則）。
//!
//! FTP 的控制連線與資料連線是分開的：被動模式下伺服器會在回覆裡告訴用戶端
//! 「資料請連到某個位址與埠」。單純轉發控制連線的話，用戶端會直接去連那個內網位址，
//! 既連不到、也不會經過 VPN。所以這裡會讀控制連線上的回覆：
//!
//! - 看到 `227`（PASV）或 `229`（EPSV）時，在本機另開一個臨時監聽埠，
//!   把回覆改寫成本機位址，並把連進來的資料連線經 VPN 轉到伺服器指定的埠。
//! - 主動模式（`PORT`／`EPRT`）需要伺服器反向連回用戶端，無法經由本地轉發達成，直接回覆 502。
//! - 用戶端以 `AUTH TLS` 升級成加密連線後就看不到回覆內容，之後改為單純轉發
//!   （這時資料連線無法處理，FTPS 請改用 SOCKS5）。
//!
//! 資料連線一律連到「控制連線的目標主機」，不採用伺服器回覆裡的位址，
//! 以免被伺服器引導去連別的主機。

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

use crate::interface_proxy::{resolve_ipv4, Outbound, OutboundStream};
use std::sync::Arc;

use crate::state::{SharedHandle, Traffic};

/// FTP 控制連線的預設連接埠；目標是這個埠的 port forward 規則會改用本模組。
pub const FTP_PORT: u16 = 21;

/// 控制連線單行的長度上限；超過就不再逐行解析，原樣送出。
const MAX_LINE: usize = 8192;
/// 臨時資料埠等待用戶端連進來的時間。
const DATA_ACCEPT_TIMEOUT: Duration = Duration::from_secs(60);
const READ_BUFFER: usize = 4096;

const REPLY_NO_ACTIVE: &[u8] =
    b"502 Active mode is not supported through RustVPN port forwarding; use passive mode.\r\n";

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
            session(inbound, peer, dest, outbound, log, tag, traffic).await
        }
    })
    .await;
}

/// 伺服器回覆裡的被動模式資訊。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Passive {
    /// `227`：位址與埠（位址不採用）。
    Pasv(u16),
    /// `229`：只有埠。
    Epsv(u16),
}

/// 需要特別處理的用戶端指令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    /// `PORT`／`EPRT`：主動模式。
    Active,
    /// `AUTH`：要求升級為 TLS。
    Auth,
    Other,
}

fn classify_command(line: &[u8]) -> Command {
    let verb: Vec<u8> = line
        .iter()
        .take_while(|byte| byte.is_ascii_alphabetic())
        .map(u8::to_ascii_uppercase)
        .collect();
    match verb.as_slice() {
        b"PORT" | b"EPRT" => Command::Active,
        b"AUTH" => Command::Auth,
        _ => Command::Other,
    }
}

/// 解析伺服器的被動模式回覆；不是 `227`／`229` 或格式不對時回傳 `None`。
fn parse_passive(line: &[u8]) -> Option<Passive> {
    let text: &str = std::str::from_utf8(line).ok()?;
    if let Some(rest) = text.strip_prefix("227 ") {
        // 取最後 6 個數字：h1,h2,h3,h4,p1,p2。
        let numbers: Vec<u8> = rest
            .split(|ch: char| !ch.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .map(str::parse::<u8>)
            .collect::<Result<Vec<u8>, _>>()
            .ok()?;
        let tail: &[u8] = numbers.get(numbers.len().checked_sub(6)?..)?;
        let port: u16 = u16::from_be_bytes([tail[4], tail[5]]);
        return (port != 0).then_some(Passive::Pasv(port));
    }
    if let Some(rest) = text.strip_prefix("229 ") {
        let after: &str = rest.split_once("|||")?.1;
        let port: u16 = after.split_once('|')?.0.parse().ok()?;
        return (port != 0).then_some(Passive::Epsv(port));
    }
    None
}

/// 把被動模式回覆改寫成本機的臨時資料埠。
fn rewrite_passive(kind: Passive, local_ip: Ipv4Addr, local_port: u16) -> Vec<u8> {
    match kind {
        Passive::Pasv(_) => {
            let [a, b, c, d] = local_ip.octets();
            let [high, low] = local_port.to_be_bytes();
            format!("227 Entering Passive Mode ({a},{b},{c},{d},{high},{low}).\r\n").into_bytes()
        }
        Passive::Epsv(_) => {
            format!("229 Entering Extended Passive Mode (|||{local_port}|)\r\n").into_bytes()
        }
    }
}

/// 是否為回覆的最後一行（三位數代碼後面接空白），回傳代碼。
fn final_reply_code(line: &[u8]) -> Option<&[u8]> {
    match line {
        [a, b, c, b' ', ..] if [a, b, c].iter().all(|byte| byte.is_ascii_digit()) => line.get(..3),
        _ => None,
    }
}

/// 把收到的位元組切成一行一行；過長的行原樣吐出，不無限累積。
#[derive(Default)]
struct LineBuffer {
    pending: Vec<u8>,
}

impl LineBuffer {
    fn push(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.pending.extend_from_slice(data);
        let mut lines: Vec<Vec<u8>> = Vec::new();
        while let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
            let rest: Vec<u8> = self.pending.split_off(end + 1);
            lines.push(std::mem::replace(&mut self.pending, rest));
        }
        if self.pending.len() > MAX_LINE {
            lines.push(std::mem::take(&mut self.pending));
        }
        lines
    }

    fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.pending)
    }
}

/// 一條 FTP 控制連線。
async fn session(
    inbound: TcpStream,
    peer: SocketAddr,
    dest: SocketAddrV4,
    outbound: Outbound,
    log: SharedHandle,
    tag: String,
    traffic: Arc<Traffic>,
) -> io::Result<()> {
    let IpAddr::V4(local_ip) = inbound.local_addr()?.ip() else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "FTP 轉發只支援 IPv4 的監聽位址",
        ));
    };
    inbound.set_nodelay(true)?;

    let upstream: OutboundStream = outbound
        .connect(dest)
        .await
        .map_err(|err| io::Error::new(err.kind(), format!("經 VPN 連線 {dest} 失敗：{err}")))?;
    log.info(format!("[{tag}] {peer} ⇄ {dest}（FTP）"));

    // 這條連線衍生的所有工作（控制連線的橋接、各條資料連線）；本函式結束或被中止時一併結束。
    let mut tasks: JoinSet<()> = JoinSet::new();
    let server: TcpStream = bridge(upstream, &mut tasks, Arc::clone(&traffic)).await?;

    let (mut client_read, mut client_write) = inbound.into_split();
    let (mut server_read, mut server_write) = server.into_split();
    let mut client_lines: LineBuffer = LineBuffer::default();
    let mut server_lines: LineBuffer = LineBuffer::default();
    let mut client_chunk: [u8; READ_BUFFER] = [0; READ_BUFFER];
    let mut server_chunk: [u8; READ_BUFFER] = [0; READ_BUFFER];
    // 用戶端送出 AUTH 後，等伺服器的回覆決定是否進入加密（之後不再解析）。
    let mut auth_pending: bool = false;
    let mut opaque: bool = false;

    loop {
        tokio::select! {
            read = client_read.read(&mut client_chunk) => {
                let count: usize = read?;
                if count == 0 {
                    break;
                }
                let data: &[u8] = &client_chunk[..count];
                if opaque {
                    server_write.write_all(data).await?;
                    continue;
                }
                for line in client_lines.push(data) {
                    match classify_command(&line) {
                        Command::Active => client_write.write_all(REPLY_NO_ACTIVE).await?,
                        Command::Auth => {
                            auth_pending = true;
                            server_write.write_all(&line).await?;
                        }
                        Command::Other => server_write.write_all(&line).await?,
                    }
                }
            }
            read = server_read.read(&mut server_chunk) => {
                let count: usize = read?;
                if count == 0 {
                    break;
                }
                let data: &[u8] = &server_chunk[..count];
                if opaque {
                    client_write.write_all(data).await?;
                    continue;
                }
                for line in server_lines.push(data) {
                    if opaque {
                        client_write.write_all(&line).await?;
                        continue;
                    }
                    if auth_pending {
                        if let Some(code) = final_reply_code(&line) {
                            auth_pending = false;
                            if code == b"234" {
                                opaque = true;
                                log.warn(format!(
                                    "[{tag}] 用戶端啟用了 FTP over TLS，無法處理資料連線；FTPS 請改用 SOCKS5"
                                ));
                            }
                        }
                    }
                    let reply: Vec<u8> = match parse_passive(&line) {
                        Some(kind) if !opaque => {
                            let (Passive::Pasv(port) | Passive::Epsv(port)) = kind;
                            let data_dest: SocketAddrV4 = SocketAddrV4::new(*dest.ip(), port);
                            let local_port: u16 =
                                open_data_channel(local_ip, peer.ip(), data_dest, &outbound, &mut tasks, Arc::clone(&traffic))
                                    .await?;
                            rewrite_passive(kind, local_ip, local_port)
                        }
                        _ => line,
                    };
                    client_write.write_all(&reply).await?;
                }
                if opaque {
                    // 進入加密後，把兩邊還沒湊成一行的殘餘資料原樣送出。
                    flush(&mut client_write, server_lines.take()).await?;
                    flush(&mut server_write, client_lines.take()).await?;
                }
            }
            // 回收已結束的資料連線工作。
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
        }
    }
    Ok(())
}

async fn flush(writer: &mut OwnedWriteHalf, data: Vec<u8>) -> io::Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    writer.write_all(&data).await
}

/// 把出口連線接到一條本機的 TCP 連線上，讓控制連線可以逐行讀寫。
///
/// `OutboundStream` 只提供整條轉發（`relay`），這裡用一對 loopback 連線當轉接頭，
/// 轉發層就不需要知道出口是實體網卡還是內建通道。
async fn bridge(
    upstream: OutboundStream,
    tasks: &mut JoinSet<()>,
    traffic: Arc<Traffic>,
) -> io::Result<TcpStream> {
    let listener: TcpListener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let near: TcpStream = TcpStream::connect(listener.local_addr()?).await?;
    let (far, far_peer) = listener.accept().await?;
    // 確認連進來的就是自己剛建立的那一條，不是同機其他程式搶先連上的。
    if far_peer != near.local_addr()? {
        return Err(io::Error::other("FTP 轉發的內部連線被其他程式搶先占用"));
    }
    near.set_nodelay(true)?;
    tasks.spawn(async move {
        let _ = upstream.relay(far, &traffic).await;
    });
    Ok(near)
}

/// 開一個臨時資料埠：只接受來自同一個用戶端位址的一條連線，經 VPN 轉到 `dest`。
async fn open_data_channel(
    local_ip: Ipv4Addr,
    client_ip: IpAddr,
    dest: SocketAddrV4,
    outbound: &Outbound,
    tasks: &mut JoinSet<()>,
    traffic: Arc<Traffic>,
) -> io::Result<u16> {
    let listener: TcpListener = TcpListener::bind((local_ip, 0)).await?;
    let port: u16 = listener.local_addr()?.port();
    let outbound: Outbound = outbound.clone();
    tasks.spawn(async move {
        let accept = async {
            loop {
                let (stream, from) = listener.accept().await?;
                if from.ip() == client_ip {
                    return io::Result::Ok(stream);
                }
            }
        };
        let Ok(Ok(stream)) = tokio::time::timeout(DATA_ACCEPT_TIMEOUT, accept).await else {
            return;
        };
        if let Ok(upstream) = outbound.connect(dest).await {
            let _ = upstream.relay(stream, &traffic).await;
        }
    });
    Ok(port)
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncBufReadExt, BufReader};

    use super::*;
    use crate::interface_proxy::VpnInterface;
    use crate::state::Shared;

    #[test]
    fn parses_passive_replies() {
        assert_eq!(
            parse_passive(b"227 Entering Passive Mode (198,51,100,7,195,80).\r\n"),
            Some(Passive::Pasv(50000))
        );
        assert_eq!(
            parse_passive(b"227 =198,51,100,7,4,1\r\n"),
            Some(Passive::Pasv(1025))
        );
        assert_eq!(
            parse_passive(b"229 Entering Extended Passive Mode (|||50001|)\r\n"),
            Some(Passive::Epsv(50001))
        );
        assert_eq!(
            parse_passive(b"227 Entering Passive Mode (1,2,3)\r\n"),
            None
        );
        assert_eq!(parse_passive(b"227 (1,2,3,4,999,1)\r\n"), None);
        assert_eq!(
            parse_passive(b"226 Transfer complete (1,2,3,4,5,6)\r\n"),
            None
        );
        assert_eq!(parse_passive(b"227-(1,2,3,4,5,6)\r\n"), None);
    }

    #[test]
    fn rewrites_to_local_endpoint() {
        let local: Ipv4Addr = Ipv4Addr::LOCALHOST;
        assert_eq!(
            rewrite_passive(Passive::Pasv(1), local, 50000),
            b"227 Entering Passive Mode (127,0,0,1,195,80).\r\n"
        );
        assert_eq!(
            rewrite_passive(Passive::Epsv(1), local, 50001),
            b"229 Entering Extended Passive Mode (|||50001|)\r\n"
        );
    }

    #[test]
    fn classifies_commands_and_splits_lines() {
        assert_eq!(classify_command(b"port 1,2,3,4,5,6\r\n"), Command::Active);
        assert_eq!(
            classify_command(b"EPRT |1|192.0.2.1|5|\r\n"),
            Command::Active
        );
        assert_eq!(classify_command(b"AUTH TLS\r\n"), Command::Auth);
        assert_eq!(classify_command(b"PASV\r\n"), Command::Other);
        assert_eq!(final_reply_code(b"234 ok\r\n"), Some(&b"234"[..]));
        assert_eq!(final_reply_code(b"234-more\r\n"), None);

        let mut buffer: LineBuffer = LineBuffer::default();
        assert!(buffer.push(b"USER a").is_empty());
        assert_eq!(
            buffer.push(b"b\r\nPASV\r\nLI"),
            vec![b"USER ab\r\n".to_vec(), b"PASV\r\n".to_vec()]
        );
        assert_eq!(buffer.take(), b"LI");
    }

    /// 假的 FTP 伺服器：回應 PASV／EPSV，並在資料連線上送出固定內容。
    async fn fake_server() -> SocketAddr {
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            writer.write_all(b"220 ready\r\n").await.unwrap();
            while let Ok(Some(line)) = lines.next_line().await {
                let data: TcpListener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port: u16 = data.local_addr().unwrap().port();
                let [high, low] = port.to_be_bytes();
                let reply: String = match line.as_str() {
                    // 故意回報一個不相干的位址：轉發層必須忽略它，改連控制連線的主機。
                    "PASV" => format!("227 Entering Passive Mode (203,0,113,9,{high},{low}).\r\n"),
                    "EPSV" => format!("229 Entering Extended Passive Mode (|||{port}|)\r\n"),
                    other => format!("500 unexpected {other}\r\n"),
                };
                tokio::spawn(async move {
                    let (mut conn, _) = data.accept().await.unwrap();
                    conn.write_all(b"DATA").await.unwrap();
                });
                writer.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        addr
    }

    #[tokio::test]
    async fn passive_data_connections_go_through_the_forwarder() {
        let server: SocketAddr = fake_server().await;
        let shared: SharedHandle = Shared::new(eframe::egui::Context::default());
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local: SocketAddr = listener.local_addr().unwrap();
        let outbound: Outbound = Outbound::Interface(VpnInterface {
            name: "lo".to_owned(),
            ip: Ipv4Addr::LOCALHOST,
            index: None,
        });
        let traffic: Arc<Traffic> = Arc::new(Traffic::default());
        tokio::spawn(run(
            listener,
            "127.0.0.1".to_owned(),
            server.port(),
            outbound,
            shared,
            "test".to_owned(),
            Arc::clone(&traffic),
        ));

        let control: TcpStream = TcpStream::connect(local).await.unwrap();
        let (reader, mut writer) = control.into_split();
        let mut lines = BufReader::new(reader).lines();
        assert_eq!(lines.next_line().await.unwrap().unwrap(), "220 ready");

        // 主動模式由轉發層直接拒絕，不會送到伺服器。
        writer.write_all(b"PORT 127,0,0,1,4,1\r\n").await.unwrap();
        assert!(lines
            .next_line()
            .await
            .unwrap()
            .unwrap()
            .starts_with("502 "));

        for command in ["PASV", "EPSV"] {
            writer
                .write_all(format!("{command}\r\n").as_bytes())
                .await
                .unwrap();
            let reply: String = lines.next_line().await.unwrap().unwrap();
            let kind: Passive =
                parse_passive(format!("{reply}\r\n").as_bytes()).expect("被動模式回覆");
            let (Passive::Pasv(port) | Passive::Epsv(port)) = kind;
            if command == "PASV" {
                assert!(reply.contains("(127,0,0,1,"), "位址應改寫為本機：{reply}");
            }
            let mut data: TcpStream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let mut received: Vec<u8> = Vec::new();
            data.read_to_end(&mut received).await.unwrap();
            assert_eq!(received, b"DATA");
        }

        // 控制連線與兩條資料連線的位元組都要計入流量（下載至少包含兩次 "DATA"）。
        let (up, down): (u64, u64) = traffic.snapshot();
        assert!(up >= 12, "上傳應包含 PASV 與 EPSV 指令：{up}");
        assert!(down >= 8, "下載應包含兩條資料連線：{down}");
    }
}
