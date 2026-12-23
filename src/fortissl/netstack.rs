//! 使用者空間的 TCP/IP 堆疊（smoltcp），跑在 PPP 通道上。
//!
//! 這是內建後端能做到「完全不碰系統」的關鍵：通道裡的 IP 封包由本程式自己組裝與解析，
//! 不建立虛擬網卡、不需要系統管理員權限，系統路由表一筆都不會變。
//!
//! 結構：一個工作（`run`）獨占 smoltcp 的 `Interface` 與 `SocketSet`；
//! 轉發層透過 `NetstackHandle::connect` 取得 `VirtualStream`，再以通道（channel）交換位元組。

use std::collections::VecDeque;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp;
use smoltcp::time::Instant as StackInstant;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc::error::{TryRecvError, TrySendError};
use tokio::sync::{mpsc, oneshot, Notify};

use super::ppp::MRU;
use crate::state::Traffic;

const SOCKET_BUFFER: usize = 128 * 1024;
const CHUNK: usize = 16 * 1024;
const STREAM_CHANNEL: usize = 16;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 沒有任何事件時的最長輪詢間隔。
const MAX_IDLE: Duration = Duration::from_millis(500);
const FIRST_LOCAL_PORT: u16 = 49152;

/// 一條經由 VPN 通道的虛擬 TCP 連線（轉發層這一端）。
pub struct VirtualStream {
    to_stack: mpsc::Sender<Vec<u8>>,
    from_stack: mpsc::Receiver<Vec<u8>>,
    wake: Arc<Notify>,
}

impl VirtualStream {
    /// 在本機 TCP 連線與虛擬連線之間雙向轉發，直到兩個方向都結束。
    pub async fn relay(self, mut inbound: TcpStream, traffic: &Traffic) -> io::Result<()> {
        let Self {
            to_stack,
            mut from_stack,
            wake,
        } = self;
        let (mut reader, mut writer) = inbound.split();

        let upload = async {
            let mut buffer: Vec<u8> = vec![0; CHUNK];
            loop {
                let count: usize = reader.read(&mut buffer).await?;
                if count == 0 || to_stack.send(buffer[..count].to_vec()).await.is_err() {
                    break;
                }
                traffic.add_up(count);
                wake.notify_one();
            }
            // 丟棄送端 = 告知堆疊「本機已送完」，堆疊會對遠端送出 FIN。
            drop(to_stack);
            wake.notify_one();
            io::Result::Ok(())
        };
        let download = async {
            while let Some(data) = from_stack.recv().await {
                writer.write_all(&data).await?;
                traffic.add_down(data.len());
                // 通道騰出空位，請堆疊繼續從 Socket 取資料。
                wake.notify_one();
            }
            writer.shutdown().await
        };
        let result: io::Result<((), ())> = tokio::try_join!(upload, download);
        // 任一方向出錯時兩邊的通道都會被丟棄，堆疊據此重設連線。
        wake.notify_one();
        result.map(|_| ())
    }
}

struct ConnectRequest {
    dest: SocketAddrV4,
    reply: oneshot::Sender<io::Result<VirtualStream>>,
}

/// 轉發層用來建立連線的控制代碼（可任意複製）。
#[derive(Clone)]
pub struct NetstackHandle {
    ip: Ipv4Addr,
    commands: mpsc::Sender<ConnectRequest>,
    wake: Arc<Notify>,
}

impl NetstackHandle {
    pub fn ip(&self) -> Ipv4Addr {
        self.ip
    }

    /// 經 VPN 通道連線到目標。
    pub async fn connect(&self, dest: SocketAddrV4) -> io::Result<VirtualStream> {
        let (reply, response) = oneshot::channel::<io::Result<VirtualStream>>();
        let closed = || io::Error::new(io::ErrorKind::NotConnected, "VPN 通道已關閉");
        self.commands
            .send(ConnectRequest { dest, reply })
            .await
            .map_err(|_| closed())?;
        self.wake.notify_one();
        response.await.map_err(|_| closed())?
    }
}

/// 建立堆疊。回傳控制代碼與要交給 `tokio::spawn` 的工作。
///
/// - `inbound`：通道收到、要交給堆疊的 IP 封包。
/// - `outbound`：堆疊產生、要送進通道的 IP 封包。
pub fn create(
    ip: Ipv4Addr,
    inbound: mpsc::Receiver<Vec<u8>>,
    outbound: mpsc::Sender<Vec<u8>>,
) -> (
    NetstackHandle,
    impl std::future::Future<Output = ()> + Send + 'static,
) {
    let (commands, command_rx) = mpsc::channel::<ConnectRequest>(32);
    let wake: Arc<Notify> = Arc::new(Notify::new());
    let handle: NetstackHandle = NetstackHandle {
        ip,
        commands,
        wake: wake.clone(),
    };
    (handle, run(ip, inbound, outbound, command_rx, wake))
}

// ---------------------------------------------------------------------------
// smoltcp 裝置：兩個封包佇列
// ---------------------------------------------------------------------------

#[derive(Default)]
struct QueueDevice {
    rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
}

struct QueueRxToken(Vec<u8>);

struct QueueTxToken<'a>(&'a mut VecDeque<Vec<u8>>);

impl RxToken for QueueRxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

impl TxToken for QueueTxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut packet: Vec<u8> = vec![0; len];
        let result: R = f(&mut packet);
        self.0.push_back(packet);
        result
    }
}

impl Device for QueueDevice {
    type RxToken<'a> = QueueRxToken;
    type TxToken<'a> = QueueTxToken<'a>;

    fn receive(
        &mut self,
        _timestamp: StackInstant,
    ) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let packet: Vec<u8> = self.rx.pop_front()?;
        Some((QueueRxToken(packet), QueueTxToken(&mut self.tx)))
    }

    fn transmit(&mut self, _timestamp: StackInstant) -> Option<Self::TxToken<'_>> {
        Some(QueueTxToken(&mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities: DeviceCapabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ip;
        capabilities.max_transmission_unit = usize::from(MRU);
        capabilities
    }
}

// ---------------------------------------------------------------------------
// 連線狀態
// ---------------------------------------------------------------------------

struct Connection {
    socket: SocketHandle,
    /// 尚未交給轉發層的回覆通道與串流（連線建立前）。
    pending_open: Option<(oneshot::Sender<io::Result<VirtualStream>>, VirtualStream)>,
    open_deadline: tokio::time::Instant,
    from_app: mpsc::Receiver<Vec<u8>>,
    /// 轉發層已不再送資料（本機端關閉寫入）。
    app_finished: bool,
    close_sent: bool,
    /// 已從 `from_app` 取出、尚未完全寫進 Socket 的資料與位移。
    partial: Option<(Vec<u8>, usize)>,
    /// `None` 代表已通知轉發層「遠端不會再有資料」。
    to_app: Option<mpsc::Sender<Vec<u8>>>,
    /// 已呼叫 `abort()`：保留到下一輪 poll 把 RST 送出後再移除。
    aborted: bool,
}

impl Connection {
    /// 推進一條連線。回傳 `false` 代表連線已結束，可以移除。
    fn pump(&mut self, socket: &mut tcp::Socket<'_>) -> bool {
        if self.aborted {
            return false;
        }
        if self.pending_open.is_some() {
            return self.pump_opening(socket);
        }

        // 轉發層 → 遠端
        loop {
            if self.partial.is_none() {
                match self.from_app.try_recv() {
                    Ok(data) => self.partial = Some((data, 0)),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.app_finished = true;
                        break;
                    }
                }
            }
            let Some((data, offset)) = self.partial.as_mut() else {
                break;
            };
            if !socket.can_send() {
                if !socket.may_send() {
                    // 遠端已關閉，剩下的資料送不出去了。
                    self.partial = None;
                }
                break;
            }
            let written: usize = socket.send_slice(&data[*offset..]).unwrap_or(0);
            *offset += written;
            if *offset >= data.len() {
                self.partial = None;
            } else if written == 0 {
                break;
            }
        }
        if self.app_finished && self.partial.is_none() && !self.close_sent {
            socket.close();
            self.close_sent = true;
        }

        // 遠端 → 轉發層（通道滿了就先不取，讓 TCP 視窗自然產生背壓）
        if let Some(sender) = self.to_app.as_ref() {
            let mut receiver_gone: bool = sender.is_closed();
            while !receiver_gone && socket.can_recv() {
                match sender.try_reserve() {
                    Ok(permit) => {
                        let data: Vec<u8> = socket
                            .recv(|buffer| {
                                let count: usize = buffer.len().min(CHUNK);
                                (count, buffer[..count].to_vec())
                            })
                            .unwrap_or_default();
                        if data.is_empty() {
                            break;
                        }
                        permit.send(data);
                    }
                    Err(TrySendError::Full(())) => break,
                    Err(TrySendError::Closed(())) => {
                        receiver_gone = true;
                        break;
                    }
                }
            }
            if receiver_gone {
                // 轉發層已放棄這條連線：直接重設。
                socket.abort();
                self.to_app = None;
                self.aborted = true;
                return true;
            } else if !socket.may_recv() && !socket.can_recv() {
                // 遠端已送完：丟棄送端，轉發層會讀到 EOF。
                self.to_app = None;
            }
        }

        socket.is_open() || self.to_app.is_some()
    }

    fn pump_opening(&mut self, socket: &mut tcp::Socket<'_>) -> bool {
        let failure: Option<io::Error> = if socket.may_send() {
            None
        } else if !socket.is_open() {
            Some(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "目標拒絕連線",
            ))
        } else if tokio::time::Instant::now() >= self.open_deadline {
            socket.abort();
            self.aborted = true;
            Some(io::Error::new(
                io::ErrorKind::TimedOut,
                "經 VPN 連線逾時（目標沒有回應）",
            ))
        } else {
            return true;
        };
        let Some((reply, stream)) = self.pending_open.take() else {
            return false;
        };
        match failure {
            None => {
                // 轉發層已不等了（例如用戶端斷線）：之後的 pump 會發現通道關閉並重設連線。
                let _ = reply.send(Ok(stream));
                true
            }
            Some(error) => {
                let _ = reply.send(Err(error));
                // 逾時的連線多留一輪，讓 RST 送出去。
                self.aborted
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 主迴圈
// ---------------------------------------------------------------------------

async fn run(
    ip: Ipv4Addr,
    mut inbound: mpsc::Receiver<Vec<u8>>,
    outbound: mpsc::Sender<Vec<u8>>,
    mut commands: mpsc::Receiver<ConnectRequest>,
    wake: Arc<Notify>,
) {
    let mut device: QueueDevice = QueueDevice::default();
    let mut config: Config = Config::new(HardwareAddress::Ip);
    config.random_seed = rand_seed();
    let mut iface: Interface = Interface::new(config, &mut device, StackInstant::now());
    iface.update_ip_addrs(|addresses| {
        let _ = addresses.push(IpCidr::new(IpAddress::Ipv4(ip), 32));
    });
    // 點對點鏈路：所有目的地都直接丟進通道，閘道位址只是形式上需要。
    let _ = iface.routes_mut().add_default_ipv4_route(ip);

    let mut sockets: SocketSet<'static> = SocketSet::new(Vec::new());
    let mut connections: Vec<Connection> = Vec::new();
    let mut next_port: u16 = FIRST_LOCAL_PORT;

    loop {
        // 1. 推進堆疊與每條連線；跑兩輪讓「剛寫進 Socket 的資料」在同一次喚醒內送出。
        for _ in 0..2 {
            iface.poll(StackInstant::now(), &mut device, &mut sockets);
            connections.retain_mut(|connection| {
                let alive: bool =
                    connection.pump(sockets.get_mut::<tcp::Socket>(connection.socket));
                if !alive {
                    sockets.remove(connection.socket);
                }
                alive
            });
        }
        iface.poll(StackInstant::now(), &mut device, &mut sockets);

        // 2. 把堆疊產生的封包送進通道。通道塞滿時丟棄封包，TCP 會自行重傳。
        for packet in device.tx.drain(..) {
            if let Err(TrySendError::Closed(_)) = outbound.try_send(packet) {
                return;
            }
        }

        // 3. 等待下一個事件
        let delay: Duration = iface
            .poll_delay(StackInstant::now(), &sockets)
            .map(|delay| Duration::from_micros(delay.total_micros()))
            .unwrap_or(MAX_IDLE)
            .min(MAX_IDLE);
        tokio::select! {
            packet = inbound.recv() => match packet {
                Some(packet) => {
                    device.rx.push_back(packet);
                    // 一次收完已到達的封包，減少喚醒次數。
                    while let Ok(more) = inbound.try_recv() {
                        device.rx.push_back(more);
                    }
                }
                // 通道已關閉：結束，所有連線隨之丟棄，轉發層會讀到 EOF。
                None => return,
            },
            request = commands.recv() => match request {
                Some(request) => {
                    let local_port: u16 = next_port;
                    next_port = if next_port == u16::MAX { FIRST_LOCAL_PORT } else { next_port + 1 };
                    open_connection(request, local_port, &mut iface, &mut sockets, &mut connections, &wake);
                }
                None => return,
            },
            _ = wake.notified() => {}
            _ = tokio::time::sleep(delay) => {}
        }
    }
}

fn open_connection(
    request: ConnectRequest,
    local_port: u16,
    iface: &mut Interface,
    sockets: &mut SocketSet<'static>,
    connections: &mut Vec<Connection>,
    wake: &Arc<Notify>,
) {
    let mut socket: tcp::Socket<'static> = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0; SOCKET_BUFFER]),
        tcp::SocketBuffer::new(vec![0; SOCKET_BUFFER]),
    );
    // 關閉 Nagle 降低 RDP 延遲；Keep-Alive 讓閒置連線不被中途的防火牆切斷。
    socket.set_nagle_enabled(false);
    socket.set_keep_alive(Some(smoltcp::time::Duration::from_secs(30)));
    socket.set_timeout(Some(smoltcp::time::Duration::from_secs(120)));

    let remote: (IpAddress, u16) = (IpAddress::Ipv4(*request.dest.ip()), request.dest.port());
    if let Err(error) = socket.connect(iface.context(), remote, local_port) {
        let _ = request.reply.send(Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("無法連線到 {}：{error}", request.dest),
        )));
        return;
    }

    let (to_stack, from_app) = mpsc::channel::<Vec<u8>>(STREAM_CHANNEL);
    let (to_app, from_stack) = mpsc::channel::<Vec<u8>>(STREAM_CHANNEL);
    let stream: VirtualStream = VirtualStream {
        to_stack,
        from_stack,
        wake: wake.clone(),
    };
    connections.push(Connection {
        socket: sockets.add(socket),
        pending_open: Some((request.reply, stream)),
        open_deadline: tokio::time::Instant::now() + CONNECT_TIMEOUT,
        from_app,
        app_finished: false,
        close_sent: false,
        partial: None,
        to_app: Some(to_app),
        aborted: false,
    });
}

/// TCP 初始序號等用途的亂數種子（不需要密碼學強度）。
fn rand_seed() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish()
}

pub(super) fn random_u32() -> u32 {
    rand_seed() as u32
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;

    const SERVER_IP: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 1);
    const CLIENT_IP: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 2);
    const ECHO_PORT: u16 = 7;

    /// 模擬通道另一端的主機：另一個 smoltcp 介面，在 7 號埠回聲。
    async fn echo_peer(mut inbound: mpsc::Receiver<Vec<u8>>, outbound: mpsc::Sender<Vec<u8>>) {
        let mut device: QueueDevice = QueueDevice::default();
        let mut iface: Interface = Interface::new(
            Config::new(HardwareAddress::Ip),
            &mut device,
            StackInstant::now(),
        );
        iface.update_ip_addrs(|addresses| {
            let _ = addresses.push(IpCidr::new(IpAddress::Ipv4(SERVER_IP), 32));
        });
        let _ = iface.routes_mut().add_default_ipv4_route(SERVER_IP);

        let mut sockets: SocketSet<'static> = SocketSet::new(Vec::new());
        let mut listener: tcp::Socket<'static> = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; SOCKET_BUFFER]),
            tcp::SocketBuffer::new(vec![0; SOCKET_BUFFER]),
        );
        listener.listen(ECHO_PORT).unwrap();
        let handle: SocketHandle = sockets.add(listener);

        loop {
            iface.poll(StackInstant::now(), &mut device, &mut sockets);
            let socket: &mut tcp::Socket = sockets.get_mut::<tcp::Socket>(handle);
            let room: usize = socket.send_capacity() - socket.send_queue();
            if room > 0 && socket.can_recv() {
                let data: Vec<u8> = socket
                    .recv(|buffer| {
                        let count: usize = buffer.len().min(room);
                        (count, buffer[..count].to_vec())
                    })
                    .unwrap();
                socket.send_slice(&data).unwrap();
            }
            if socket.state() == tcp::State::CloseWait {
                socket.close();
            }
            iface.poll(StackInstant::now(), &mut device, &mut sockets);
            for packet in device.tx.drain(..) {
                if outbound.send(packet).await.is_err() {
                    return;
                }
            }
            tokio::select! {
                packet = inbound.recv() => match packet {
                    Some(packet) => device.rx.push_back(packet),
                    None => return,
                },
                _ = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
        }
    }

    fn start_stack() -> NetstackHandle {
        let (client_out, server_in) = mpsc::channel::<Vec<u8>>(512);
        let (server_out, client_in) = mpsc::channel::<Vec<u8>>(512);
        tokio::spawn(echo_peer(server_in, server_out));
        let (handle, task) = create(CLIENT_IP, client_in, client_out);
        tokio::spawn(task);
        handle
    }

    /// 1 MB 資料經「本機 TCP → 虛擬連線 → 對端回聲」來回一趟，內容必須完全相同，且能正常關閉。
    #[tokio::test]
    async fn relays_large_payload_and_closes_cleanly() {
        let handle: NetstackHandle = start_stack();
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let relay = tokio::spawn(async move {
            let (inbound, _) = listener.accept().await.unwrap();
            let stream: VirtualStream = handle
                .connect(SocketAddrV4::new(SERVER_IP, ECHO_PORT))
                .await
                .unwrap();
            stream.relay(inbound, &Traffic::default()).await
        });

        let client: TcpStream = TcpStream::connect(address).await.unwrap();
        let (mut reader, mut writer) = client.into_split();
        let payload: Vec<u8> = (0..1_000_000u32).map(|index| (index % 251) as u8).collect();
        let expected: Vec<u8> = payload.clone();
        let upload = tokio::spawn(async move {
            writer.write_all(&payload).await.unwrap();
            writer.shutdown().await.unwrap();
        });

        let mut received: Vec<u8> = Vec::new();
        tokio::time::timeout(Duration::from_secs(30), reader.read_to_end(&mut received))
            .await
            .expect("應在時限內收完並讀到 EOF")
            .unwrap();
        upload.await.unwrap();
        assert_eq!(received.len(), expected.len());
        assert!(received == expected, "回聲內容應與送出的完全相同");
        tokio::time::timeout(Duration::from_secs(5), relay)
            .await
            .expect("轉發工作應結束")
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn reports_refused_connection() {
        let handle: NetstackHandle = start_stack();
        let result = handle.connect(SocketAddrV4::new(SERVER_IP, 9)).await;
        assert_eq!(
            result.err().map(|error| error.kind()),
            Some(io::ErrorKind::ConnectionRefused)
        );
    }
}
