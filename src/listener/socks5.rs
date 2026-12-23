//! 第二階段：本地 SOCKS5 Proxy（RFC 1928）。
//!
//! 支援範圍：無認證（只應監聽 127.0.0.1）、`CONNECT` 指令、IPv4 與網域名稱目標。
//! 所有對外連線一律綁定 VPN 網卡 IP 送出。

use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::interface_proxy::{resolve_ipv4, Outbound, OutboundStream};
use crate::state::{SharedHandle, Traffic};

const VERSION: u8 = 0x05;
const METHOD_NO_AUTH: u8 = 0x00;
const METHOD_NONE_ACCEPTABLE: u8 = 0xFF;
const CMD_CONNECT: u8 = 0x01;
const ATYP_IPV4: u8 = 0x01;
const ATYP_DOMAIN: u8 = 0x03;

const REPLY_OK: u8 = 0x00;
const REPLY_HOST_UNREACHABLE: u8 = 0x04;
const REPLY_CONNECTION_REFUSED: u8 = 0x05;
const REPLY_COMMAND_NOT_SUPPORTED: u8 = 0x07;
const REPLY_ATYP_NOT_SUPPORTED: u8 = 0x08;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn run(
    listener: TcpListener,
    outbound: Outbound,
    shared: SharedHandle,
    label: String,
    traffic: Arc<Traffic>,
) {
    super::accept_loop(listener, shared, label, move |inbound, _peer| {
        let outbound: Outbound = outbound.clone();
        let traffic: Arc<Traffic> = Arc::clone(&traffic);
        async move { serve(inbound, outbound, &traffic).await }
    })
    .await;
}

async fn serve(mut inbound: TcpStream, outbound: Outbound, traffic: &Traffic) -> io::Result<()> {
    let stream: OutboundStream =
        match tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(&mut inbound, &outbound)).await {
            Ok(result) => result?,
            Err(_) => return Err(io::Error::new(io::ErrorKind::TimedOut, "SOCKS5 交握逾時")),
        };
    let _ = stream.relay(inbound, traffic).await;
    Ok(())
}

/// 完成 SOCKS5 交握並建立經 VPN 的對外連線。
async fn handshake(inbound: &mut TcpStream, outbound: &Outbound) -> io::Result<OutboundStream> {
    // 1. 認證方式協商：VER, NMETHODS, METHODS...
    let mut head: [u8; 2] = [0; 2];
    inbound.read_exact(&mut head).await?;
    if head[0] != VERSION {
        return Err(invalid("不是 SOCKS5 請求"));
    }
    let mut methods: Vec<u8> = vec![0; usize::from(head[1])];
    inbound.read_exact(&mut methods).await?;
    if !methods.contains(&METHOD_NO_AUTH) {
        inbound
            .write_all(&[VERSION, METHOD_NONE_ACCEPTABLE])
            .await?;
        return Err(invalid("用戶端不支援無認證模式"));
    }
    inbound.write_all(&[VERSION, METHOD_NO_AUTH]).await?;

    // 2. 連線請求：VER, CMD, RSV, ATYP, DST.ADDR, DST.PORT
    let mut request: [u8; 4] = [0; 4];
    inbound.read_exact(&mut request).await?;
    if request[0] != VERSION {
        return Err(invalid("SOCKS5 請求格式錯誤"));
    }
    let host: String = match request[3] {
        ATYP_IPV4 => {
            let mut octets: [u8; 4] = [0; 4];
            inbound.read_exact(&mut octets).await?;
            Ipv4Addr::from(octets).to_string()
        }
        ATYP_DOMAIN => {
            let length: usize = usize::from(inbound.read_u8().await?);
            let mut name: Vec<u8> = vec![0; length];
            inbound.read_exact(&mut name).await?;
            String::from_utf8(name).map_err(|_| invalid("網域名稱不是有效的 UTF-8"))?
        }
        _ => {
            reply(inbound, REPLY_ATYP_NOT_SUPPORTED).await?;
            return Err(invalid("不支援的位址類型（僅支援 IPv4 與網域名稱）"));
        }
    };
    let port: u16 = inbound.read_u16().await?;
    if request[1] != CMD_CONNECT {
        reply(inbound, REPLY_COMMAND_NOT_SUPPORTED).await?;
        return Err(invalid("僅支援 CONNECT 指令"));
    }

    // 3. 解析目標並經 VPN 網卡連線
    let dest: SocketAddrV4 = match resolve_ipv4(&host, port).await {
        Ok(dest) => dest,
        Err(err) => {
            reply(inbound, REPLY_HOST_UNREACHABLE).await?;
            return Err(io::Error::new(
                err.kind(),
                format!("無法解析 {host}：{err}"),
            ));
        }
    };
    match outbound.connect(dest).await {
        Ok(stream) => {
            reply(inbound, REPLY_OK).await?;
            Ok(stream)
        }
        Err(err) => {
            reply(inbound, REPLY_CONNECTION_REFUSED).await?;
            Err(io::Error::new(
                err.kind(),
                format!("經 VPN 連線 {dest} 失敗：{err}"),
            ))
        }
    }
}

/// 回覆：VER, REP, RSV, ATYP=IPv4, BND.ADDR=0.0.0.0, BND.PORT=0
async fn reply(inbound: &mut TcpStream, code: u8) -> io::Result<()> {
    inbound
        .write_all(&[VERSION, code, 0x00, ATYP_IPV4, 0, 0, 0, 0, 0, 0])
        .await
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
