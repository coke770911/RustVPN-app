//! VPN 網卡偵測，以及「綁定 VPN 網卡 IP」的對外 TCP 連線與雙向轉發。
//!
//! 分離通道的核心在這裡：對外 Socket 在 `connect()` 之前先 `bind()` 到 VPN 網卡的 IPv4，
//! 封包因此從 VPN 介面送出；系統的 `0.0.0.0/0` 預設路由完全不動，其他程式仍走 ISP。

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use tokio::net::{TcpSocket, TcpStream};

use crate::fortissl::netstack::{NetstackHandle, VirtualStream};
use crate::state::Traffic;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// 名稱含有這些字串的網卡視為 VPN 虛擬網卡。
const VPN_NAME_HINTS: [&str; 10] = [
    "ppp",
    "tun",
    "tap",
    "forti",
    "vpn",
    "wireguard",
    "wg",
    "sslvpn",
    "anyconnect",
    "zerotier",
];

/// 一張具備 IPv4 位址的網路介面。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VpnInterface {
    pub name: String,
    pub ip: Ipv4Addr,
    /// 介面索引（macOS 以 `IP_BOUND_IF` 綁定時使用）。
    pub index: Option<u32>,
}

impl VpnInterface {
    fn looks_like_vpn(&self) -> bool {
        let name: String = self.name.to_lowercase();
        VPN_NAME_HINTS.iter().any(|hint| name.contains(hint))
    }

    /// 提示字串可以是網卡名稱的一部分（不分大小寫），或 IP／IP 前綴。
    fn matches_hint(&self, hint: &str) -> bool {
        self.name.to_lowercase().contains(&hint.to_lowercase())
            || self.ip.to_string().starts_with(hint)
    }
}

/// 列出所有非 loopback 的 IPv4 介面。
pub fn list_ipv4_interfaces() -> Vec<VpnInterface> {
    let interfaces: Vec<if_addrs::Interface> = if_addrs::get_if_addrs().unwrap_or_default();
    interfaces
        .into_iter()
        .filter(|iface| !iface.is_loopback())
        .filter_map(|iface| match iface.ip() {
            IpAddr::V4(ip) => Some(VpnInterface {
                name: iface.name.clone(),
                ip,
                index: iface.index,
            }),
            IpAddr::V6(_) => None,
        })
        .collect()
}

/// 偵測 VPN 虛擬網卡。
///
/// 1. `hint` 非空：只依提示比對。
/// 2. 有 `baseline`（連線前的介面快照）：只接受連線後「新出現」的介面，優先選名稱像 VPN 的。
/// 3. 其餘：依名稱特徵（ppp / tun / utun / Fortinet…）猜測。
pub fn detect_vpn_interface(hint: &str, baseline: Option<&[VpnInterface]>) -> Option<VpnInterface> {
    let all: Vec<VpnInterface> = list_ipv4_interfaces();
    let hint: &str = hint.trim();
    if !hint.is_empty() {
        return all.into_iter().find(|iface| iface.matches_hint(hint));
    }
    match baseline {
        Some(before) => {
            let mut added: Vec<VpnInterface> = all
                .into_iter()
                .filter(|iface| !before.contains(iface))
                .collect();
            let preferred: Option<usize> = added.iter().position(VpnInterface::looks_like_vpn);
            match preferred {
                Some(position) => Some(added.swap_remove(position)),
                None => added.into_iter().next(),
            }
        }
        None => all.into_iter().find(VpnInterface::looks_like_vpn),
    }
}

/// 指定的介面（名稱與 IP）是否仍然存在。
pub fn interface_present(target: &VpnInterface) -> bool {
    list_ipv4_interfaces()
        .iter()
        .any(|iface| iface.name == target.name && iface.ip == target.ip)
}

/// 把主機名稱或 IP 字串解析成 IPv4 位址。
///
/// 網域名稱使用系統 DNS（通常走 ISP），內網名稱可能解析失敗，因此規則建議直接填 IP。
pub async fn resolve_ipv4(host: &str, port: u16) -> io::Result<SocketAddrV4> {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(SocketAddrV4::new(ip, port));
    }
    let mut candidates = tokio::net::lookup_host((host, port)).await?;
    candidates
        .find_map(|addr| match addr {
            SocketAddr::V4(v4) => Some(v4),
            SocketAddr::V6(_) => None,
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{host} 沒有可用的 IPv4 位址"),
            )
        })
}

/// 建立一條「從 VPN 網卡送出」的 TCP 連線。
pub async fn connect_via(iface: &VpnInterface, dest: SocketAddrV4) -> io::Result<TcpStream> {
    let socket: Socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_nonblocking(true)?;
    // 關閉 Nagle 演算法，降低 RDP 這類互動式流量的延遲。
    socket.set_nodelay(true)?;
    bind_to_device(&socket, iface);
    // 核心：來源位址綁定 VPN 網卡的 IP（Port 0 交給系統挑）。
    socket.bind(&SockAddr::from(SocketAddrV4::new(iface.ip, 0)))?;

    let std_stream: std::net::TcpStream = socket.into();
    let tokio_socket: TcpSocket = TcpSocket::from_std_stream(std_stream);
    match tokio::time::timeout(CONNECT_TIMEOUT, tokio_socket.connect(SocketAddr::V4(dest))).await {
        Ok(result) => result,
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("連線 {dest} 逾時"),
        )),
    }
}

/// 額外把 Socket 綁到「介面」本身（盡力而為，失敗不視為錯誤）。
///
/// - Windows：綁定來源 IP 即可，系統會從擁有該 IP 的介面送出。
/// - Linux：路由只看目的位址，光綁來源 IP 不夠，需再以 `SO_BINDTODEVICE` 指定介面。
/// - macOS：以 `IP_BOUND_IF` 指定介面索引。
#[cfg(any(target_os = "linux", target_os = "android"))]
fn bind_to_device(socket: &Socket, iface: &VpnInterface) {
    if let Err(err) = socket.bind_device(Some(iface.name.as_bytes())) {
        tracing::debug!("SO_BINDTODEVICE({}) 失敗：{err}", iface.name);
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn bind_to_device(socket: &Socket, iface: &VpnInterface) {
    let index: Option<std::num::NonZeroU32> = iface.index.and_then(std::num::NonZeroU32::new);
    if index.is_some() {
        if let Err(err) = socket.bind_device_by_index_v4(index) {
            tracing::debug!("IP_BOUND_IF({}) 失敗：{err}", iface.name);
        }
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
)))]
fn bind_to_device(_socket: &Socket, _iface: &VpnInterface) {}

/// 對外連線的出口。轉發層只認這個型別，不需要知道背後是實體網卡還是內建通道。
#[derive(Clone)]
pub enum Outbound {
    /// 系統上的 VPN 虛擬網卡：用作業系統的 Socket，並把來源位址綁定在該網卡。
    Interface(VpnInterface),
    /// 內建 FortiGate SSL VPN 通道：連線由使用者空間的 TCP/IP 堆疊建立，完全不經過系統路由。
    Tunnel(NetstackHandle),
}

impl Outbound {
    /// VPN 端的 IPv4 位址（目標伺服器看到的來源 IP）。
    pub fn ip(&self) -> Ipv4Addr {
        match self {
            Self::Interface(iface) => iface.ip,
            Self::Tunnel(handle) => handle.ip(),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Interface(iface) => iface.name.clone(),
            Self::Tunnel(_) => "內建通道（無虛擬網卡）".to_owned(),
        }
    }

    /// 經 VPN 連線到目標。
    pub async fn connect(&self, dest: SocketAddrV4) -> io::Result<OutboundStream> {
        match self {
            Self::Interface(iface) => connect_via(iface, dest).await.map(OutboundStream::Socket),
            Self::Tunnel(handle) => handle.connect(dest).await.map(OutboundStream::Virtual),
        }
    }
}

/// 一條已建立的對外連線。
pub enum OutboundStream {
    Socket(TcpStream),
    Virtual(VirtualStream),
}

impl OutboundStream {
    /// 與本機進來的連線雙向轉發，直到任一方關閉。
    /// 經過的位元組數會累加到 `traffic`（上傳＝本機 → VPN，下載＝VPN → 本機）。
    pub async fn relay(self, mut inbound: TcpStream, traffic: &Traffic) -> io::Result<()> {
        inbound.set_nodelay(true)?;
        match self {
            Self::Socket(mut outbound) => {
                let (mut local_read, mut local_write) = inbound.split();
                let (mut remote_read, mut remote_write) = outbound.split();
                let upload = copy_counted(&mut local_read, &mut remote_write, |count| {
                    traffic.add_up(count)
                });
                let download = copy_counted(&mut remote_read, &mut local_write, |count| {
                    traffic.add_down(count)
                });
                tokio::try_join!(upload, download).map(|_| ())
            }
            Self::Virtual(stream) => stream.relay(inbound, traffic).await,
        }
    }
}

/// 單向複製直到來源結束，每寫出一段就回報位元組數；結束時關閉寫入端，把「已送完」傳給對方。
async fn copy_counted<R, W>(reader: &mut R, writer: &mut W, count: impl Fn(usize)) -> io::Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut buffer: Vec<u8> = vec![0; 16 * 1024];
    loop {
        let read: usize = reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        writer.write_all(&buffer[..read]).await?;
        count(read);
    }
    writer.shutdown().await
}
