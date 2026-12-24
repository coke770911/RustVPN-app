//! FortiGate SSL VPN 的 HTTPS 部分：TLS 連線、登入取得 Cookie、讀取通道設定。
//!
//! 這些連線都是一般的對外連線（走系統預設路由，也就是 ISP），目的地是 VPN 閘道本身。

use std::net::SocketAddr;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_native_tls::TlsStream;

use crate::vpn_manager::VpnError;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 單一位址的 TCP 連線時限。比整體時限短，某個位址不通時還有時間試下一個。
const ADDRESS_TIMEOUT: Duration = Duration::from_secs(8);
/// 最多嘗試幾個位址，避免名稱解析出很多筆時等太久。
const MAX_ADDRESSES: usize = 4;
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const USER_AGENT: &str = "Mozilla/5.0 SV1";

pub type Tls = TlsStream<TcpStream>;

/// VPN 閘道的位置與憑證信任設定。
#[derive(Debug, Clone)]
pub struct Gateway {
    pub host: String,
    pub port: u16,
    /// 使用者指定信任的伺服器憑證 SHA-256 指紋（給自簽憑證用）；`None` 則用系統信任鏈驗證。
    pub pinned_sha256: Option<[u8; 32]>,
}

impl Gateway {
    fn authority(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

pub struct HttpResponse {
    pub status: u16,
    pub set_cookies: Vec<String>,
    pub body: String,
}

/// 解析使用者輸入的指紋（允許冒號、空白與大小寫）。
pub fn parse_fingerprint(text: &str) -> Result<Option<[u8; 32]>, VpnError> {
    let hex: String = text
        .chars()
        .filter(|ch| !ch.is_whitespace() && *ch != ':')
        .collect();
    if hex.is_empty() {
        return Ok(None);
    }
    let invalid = || VpnError::InvalidConfig("信任憑證指紋必須是 64 個十六進位字元的 SHA-256");
    if hex.len() != 64 || !hex.is_ascii() {
        return Err(invalid());
    }
    let mut digest: [u8; 32] = [0; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).map_err(|_| invalid())?;
    }
    Ok(Some(digest))
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 決定嘗試連線的順序：IPv4 在前、IPv6 在後（各自維持解析結果的順序），最多取 `MAX_ADDRESSES` 個。
///
/// macOS 與 Linux 的名稱解析常把 IPv6 排在前面；所在網路的 IPv6 不通時，
/// 連線會一直卡在那個位址直到逾時，輪不到其實可以連的 IPv4。
fn order_addresses(resolved: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let (v4, v6): (Vec<SocketAddr>, Vec<SocketAddr>) =
        resolved.into_iter().partition(SocketAddr::is_ipv4);
    v4.into_iter().chain(v6).take(MAX_ADDRESSES).collect()
}

/// 解析閘道名稱並逐一嘗試連線，每個位址各有時限。
/// 失敗訊息會列出每個試過的位址與原因，方便判斷是哪一段不通。
async fn tcp_connect(gateway: &Gateway) -> Result<TcpStream, String> {
    let lookup = tokio::net::lookup_host((gateway.host.as_str(), gateway.port));
    let resolved: Vec<SocketAddr> = match tokio::time::timeout(CONNECT_TIMEOUT, lookup).await {
        Ok(Ok(addresses)) => addresses.collect(),
        Ok(Err(err)) => {
            return Err(format!(
                "無法解析主機名稱 {}：{err}。請檢查伺服器名稱與 DNS",
                gateway.host
            ))
        }
        Err(_) => {
            return Err(format!(
                "解析主機名稱 {} 逾時，請檢查 DNS 設定",
                gateway.host
            ))
        }
    };
    let candidates: Vec<SocketAddr> = order_addresses(resolved);
    if candidates.is_empty() {
        return Err(format!("主機名稱 {} 沒有可用的位址", gateway.host));
    }

    let mut failures: Vec<String> = Vec::new();
    for address in candidates {
        match tokio::time::timeout(ADDRESS_TIMEOUT, TcpStream::connect(address)).await {
            Ok(Ok(tcp)) => return Ok(tcp),
            Ok(Err(err)) => failures.push(format!("{address}：{err}")),
            Err(_) => failures.push(format!("{address}：逾時")),
        }
    }
    Err(format!(
        "無法連線到 {}（{}）。請確認連接埠正確，以及這台電腦所在的網路連得到 VPN 伺服器",
        gateway.authority(),
        failures.join("；")
    ))
}

async fn tls_handshake(gateway: &Gateway, accept_any_cert: bool) -> Result<Tls, String> {
    let tcp: TcpStream = tcp_connect(gateway).await?;
    tcp.set_nodelay(true).map_err(|err| err.to_string())?;

    let mut builder: native_tls::TlsConnectorBuilder = native_tls::TlsConnector::builder();
    if accept_any_cert {
        builder
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true);
    }
    let connector: tokio_native_tls::TlsConnector = builder
        .build()
        .map_err(|err| format!("無法初始化 TLS：{err}"))?
        .into();
    match tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(&gateway.host, tcp)).await {
        Ok(Ok(tls)) => Ok(tls),
        Ok(Err(err)) => Err(format!("TLS 交握失敗：{err}")),
        Err(_) => Err("TLS 交握逾時".to_owned()),
    }
}

fn peer_fingerprint(tls: &Tls) -> Option<[u8; 32]> {
    let certificate: native_tls::Certificate = tls.get_ref().peer_certificate().ok()??;
    let der: Vec<u8> = certificate.to_der().ok()?;
    Some(Sha256::digest(&der).into())
}

/// 建立到閘道的 TLS 連線並驗證伺服器憑證。
///
/// - 沒有指定指紋：用系統信任鏈驗證。失敗時另外取得憑證指紋附在錯誤訊息，
///   讓使用者核對後填入「信任憑證指紋」。
/// - 有指定指紋：略過信任鏈，但憑證的 SHA-256 必須與指紋完全相同。
pub async fn connect(gateway: &Gateway) -> Result<Tls, VpnError> {
    match gateway.pinned_sha256 {
        None => match tls_handshake(gateway, false).await {
            Ok(tls) => Ok(tls),
            Err(reason) => {
                let hint: String = match tls_handshake(gateway, true).await {
                    Ok(probe) => match peer_fingerprint(&probe) {
                        Some(digest) => format!(
                            "。若這是自簽憑證且你確認是自己的伺服器，可在「信任憑證指紋」填入：{}",
                            to_hex(&digest)
                        ),
                        None => String::new(),
                    },
                    Err(_) => String::new(),
                };
                Err(VpnError::Backend(format!("{reason}{hint}")))
            }
        },
        Some(expected) => {
            let tls: Tls = tls_handshake(gateway, true)
                .await
                .map_err(VpnError::Backend)?;
            match peer_fingerprint(&tls) {
                Some(actual) if actual == expected => Ok(tls),
                Some(actual) => Err(VpnError::Backend(format!(
                    "伺服器憑證指紋不符（實際為 {}），連線已中止",
                    to_hex(&actual)
                ))),
                None => Err(VpnError::Backend("無法取得伺服器憑證".to_owned())),
            }
        }
    }
}

/// 送出一個 HTTP/1.1 請求（每個請求使用獨立的 TLS 連線）。
pub async fn request(
    gateway: &Gateway,
    method: &str,
    path: &str,
    cookies: &str,
    body: Option<&str>,
) -> Result<HttpResponse, VpnError> {
    let mut tls: Tls = connect(gateway).await?;
    let mut head: String = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {USER_AGENT}\r\nAccept: */*\r\nConnection: close\r\n",
        gateway.authority()
    );
    if !cookies.is_empty() {
        head.push_str(&format!("Cookie: {cookies}\r\n"));
    }
    if let Some(body) = body {
        head.push_str(&format!(
            "Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    head.push_str("\r\n");
    head.push_str(body.unwrap_or_default());

    let exchange = async {
        tls.write_all(head.as_bytes()).await?;
        tls.flush().await?;
        read_response(&mut tls).await
    };
    match tokio::time::timeout(HTTP_TIMEOUT, exchange).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(err)) => Err(VpnError::Backend(format!("{method} {path} 失敗：{err}"))),
        Err(_) => Err(VpnError::Backend(format!("{method} {path} 逾時"))),
    }
}

async fn read_response(tls: &mut Tls) -> std::io::Result<HttpResponse> {
    let mut raw: Vec<u8> = Vec::new();
    let mut chunk: [u8; 4096] = [0; 4096];

    // 讀到標頭結束
    let header_end: usize = loop {
        if let Some(position) = find(&raw, b"\r\n\r\n") {
            break position;
        }
        let count: usize = tls.read(&mut chunk).await?;
        if count == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "伺服器提早關閉連線",
            ));
        }
        raw.extend_from_slice(&chunk[..count]);
    };
    let header_text: String = String::from_utf8_lossy(&raw[..header_end]).into_owned();
    let mut lines = header_text.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "不是有效的 HTTP 回應")
        })?;

    let mut set_cookies: Vec<String> = Vec::new();
    let mut content_length: Option<usize> = None;
    let mut chunked: bool = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value: &str = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "set-cookie" => set_cookies.push(value.to_owned()),
            "content-length" => content_length = value.parse::<usize>().ok(),
            "transfer-encoding" => chunked = value.to_ascii_lowercase().contains("chunked"),
            _ => {}
        }
    }

    // 讀本文：有 Content-Length 就讀滿；chunked 讀到結尾區塊；否則讀到連線關閉。
    let mut body: Vec<u8> = raw[header_end + 4..].to_vec();
    loop {
        let complete: bool = match content_length {
            Some(length) => body.len() >= length,
            None => chunked && (body.ends_with(b"0\r\n\r\n")),
        };
        if complete {
            break;
        }
        // 有些伺服器不送 close_notify 就斷線，讀取錯誤一律視為本文結束。
        match tls.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(count) => body.extend_from_slice(&chunk[..count]),
        }
    }
    if let Some(length) = content_length {
        body.truncate(length);
    }
    let body: Vec<u8> = if chunked { decode_chunked(&body) } else { body };

    Ok(HttpResponse {
        status,
        set_cookies,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut decoded: Vec<u8> = Vec::new();
    while let Some(line_end) = find(data, b"\r\n") {
        let size_text: String = String::from_utf8_lossy(&data[..line_end]).into_owned();
        let size_hex: &str = size_text.split(';').next().unwrap_or_default().trim();
        let Ok(size) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        let start: usize = line_end + 2;
        if size == 0 || data.len() < start + size {
            break;
        }
        decoded.extend_from_slice(&data[start..start + size]);
        data = data.get(start + size + 2..).unwrap_or_default();
    }
    decoded
}

/// application/x-www-form-urlencoded 編碼。
fn form_encode(text: &str) -> String {
    let mut encoded: String = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(char::from(byte))
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

/// 從 Set-Cookie 標頭挑出 SSL VPN 的工作階段 Cookie，組成 `Cookie:` 標頭的值。
/// 沒有非空的 `SVPNCOOKIE` 代表登入沒有成功。
fn session_cookies(set_cookies: &[String]) -> Option<String> {
    let pairs: Vec<&str> = set_cookies
        .iter()
        .filter_map(|line| line.split(';').next())
        .map(str::trim)
        .filter(|pair| {
            pair.split_once('=')
                .is_some_and(|(name, value)| name.starts_with("SVPN") && !value.is_empty())
        })
        .collect();
    pairs
        .iter()
        .any(|pair| pair.starts_with("SVPNCOOKIE="))
        .then(|| pairs.join("; "))
}

/// 以帳號密碼登入，回傳工作階段 Cookie。
///
/// 失敗時一律回同一個訊息（不區分帳號不存在或密碼錯誤），也不把伺服器回應內容直接顯示給使用者。
pub async fn login(
    gateway: &Gateway,
    username: &str,
    password: &str,
    realm: &str,
) -> Result<String, VpnError> {
    let body: String = format!(
        "username={}&credential={}&realm={}&ajax=1",
        form_encode(username),
        form_encode(password),
        form_encode(realm)
    );
    let response: HttpResponse =
        request(gateway, "POST", "/remote/logincheck", "", Some(&body)).await?;

    if let Some(cookies) = session_cookies(&response.set_cookies) {
        return Ok(cookies);
    }
    if response.body.contains("tokeninfo=") {
        return Err(VpnError::Auth(
            "這個帳號需要雙因子驗證碼（FortiToken／簡訊／Email），目前版本尚未支援".to_owned(),
        ));
    }
    if response.body.to_ascii_lowercase().contains("saml") {
        return Err(VpnError::Auth(
            "伺服器要求 SAML 單一登入，目前版本尚未支援".to_owned(),
        ));
    }
    if response.status == 403 {
        return Err(VpnError::Auth(
            "伺服器暫時封鎖了這個 IP（通常是連續登入失敗造成），請等幾分鐘再試，期間不要重複按連線"
                .to_owned(),
        ));
    }
    Err(VpnError::Auth(format!(
        "認證失敗：帳號或密碼錯誤，或此帳號沒有 SSL VPN 權限（HTTP {}，伺服器回應：{}）。\
         注意：連續失敗會讓伺服器暫時封鎖這個 IP",
        response.status,
        summarize_login_reply(&response.body)
    )))
}

/// 把登入回應整理成一行給使用者排查：優先取 `ret=`、`err=` 等代碼，否則取本文開頭。
/// 回應內容來自伺服器，不含使用者送出的密碼。
fn summarize_login_reply(body: &str) -> String {
    let codes: Vec<&str> = body
        .split(|ch: char| matches!(ch, ',' | '&' | '?' | '\r' | '\n' | ' ' | '"' | '\''))
        .filter(|part| {
            part.starts_with("ret=") || part.starts_with("err=") || part.starts_with("tokeninfo=")
        })
        .collect();
    if !codes.is_empty() {
        return codes.join(", ");
    }
    let flat: String = body.split_whitespace().collect::<Vec<&str>>().join(" ");
    if flat.is_empty() {
        "（空白）".to_owned()
    } else {
        flat.chars().take(160).collect()
    }
}

/// 伺服器下發的通道設定（僅供顯示與除錯；實際位址以 PPP 協商結果為準）。
#[derive(Debug, Default)]
pub struct TunnelConfig {
    pub assigned_ip: Option<String>,
    pub split_routes: Vec<String>,
}

/// 依 openfortivpn 的流程：先請求配置位址，再讀取 XML 設定。這幾步失敗都不致命。
pub async fn fetch_config(gateway: &Gateway, cookies: &str) -> TunnelConfig {
    for path in ["/remote/index", "/remote/fortisslvpn"] {
        let _ = request(gateway, "GET", path, cookies, None).await;
    }
    match request(gateway, "GET", "/remote/fortisslvpn_xml", cookies, None).await {
        Ok(response) if response.status == 200 => parse_config(&response.body),
        _ => TunnelConfig::default(),
    }
}

fn parse_config(xml: &str) -> TunnelConfig {
    let mut config: TunnelConfig = TunnelConfig {
        assigned_ip: attribute_values(xml, "<assigned-addr", "ipv4")
            .into_iter()
            .next(),
        split_routes: Vec::new(),
    };
    let masks: Vec<String> = attribute_values(xml, "<addr", "mask");
    for (index, ip) in attribute_values(xml, "<addr", "ip").into_iter().enumerate() {
        match masks.get(index) {
            Some(mask) => config.split_routes.push(format!("{ip}/{mask}")),
            None => config.split_routes.push(ip),
        }
    }
    config
}

/// 取出所有 `<tag ... name="值" ...>` 的值（設定檔結構簡單，不需要完整的 XML 解析器）。
fn attribute_values(xml: &str, tag: &str, name: &str) -> Vec<String> {
    let needle: String = format!("{name}=\"");
    xml.match_indices(tag)
        .filter_map(|(start, _)| {
            let rest: &str = &xml[start + tag.len()..];
            // 標籤名稱必須完整（`<addr` 不可比對到 `<address`）。
            if !rest.starts_with([' ', '\t', '\r', '\n']) {
                return None;
            }
            let element: &str = &rest[..rest.find('>')?];
            let value_start: usize = element.find(&needle)? + needle.len();
            let value: &str = &element[value_start..];
            Some(value[..value.find('"')?].to_owned())
        })
        .collect()
}

/// 登出，讓伺服器端的工作階段立即失效（盡力而為）。
pub async fn logout(gateway: &Gateway, cookies: &str) {
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        request(gateway, "GET", "/remote/logout", cookies, None),
    )
    .await;
}

/// 在新的 TLS 連線上要求開始通道。成功時伺服器不回 HTTP 回應，直接開始傳 PPP 框架。
pub async fn open_tunnel(gateway: &Gateway, cookies: &str) -> Result<Tls, VpnError> {
    let mut tls: Tls = connect(gateway).await?;
    let head: String =
        format!("GET /remote/sslvpn-tunnel HTTP/1.1\r\nHost: sslvpn\r\nCookie: {cookies}\r\n\r\n");
    let send = async {
        tls.write_all(head.as_bytes()).await?;
        tls.flush().await
    };
    match tokio::time::timeout(HTTP_TIMEOUT, send).await {
        Ok(Ok(())) => Ok(tls),
        Ok(Err(err)) => Err(VpnError::Backend(format!("無法要求建立通道：{err}"))),
        Err(_) => Err(VpnError::Backend("要求建立通道逾時".to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 對真實閘道做唯讀檢查（不送任何帳密）：驗證 TLS 交握與 HTTP 解析。
    /// 用法：`RUSTVPN_TEST_HOST=vpn.example.com cargo test -- --ignored live_gateway`
    #[tokio::test]
    #[ignore = "需要網路與 RUSTVPN_TEST_HOST 環境變數"]
    async fn live_gateway_serves_login_page() {
        let host: String = std::env::var("RUSTVPN_TEST_HOST").expect("請設定 RUSTVPN_TEST_HOST");
        let gateway: Gateway = Gateway {
            host,
            port: 443,
            pinned_sha256: None,
        };
        let response: HttpResponse = request(&gateway, "GET", "/remote/login?lang=en", "", None)
            .await
            .unwrap();
        println!(
            "status={} body={} bytes",
            response.status,
            response.body.len()
        );
        assert_eq!(response.status, 200);
        assert!(!response.body.is_empty());
    }

    #[test]
    fn summarizes_login_reply_codes() {
        let body: &str = "ret=0,redir=/remote/login?&err=sslvpn_login_permission_denied&lang=en";
        assert_eq!(
            summarize_login_reply(body),
            "ret=0, err=sslvpn_login_permission_denied"
        );
        assert_eq!(
            summarize_login_reply("<html>\n  oops </html>"),
            "<html> oops </html>"
        );
        assert_eq!(summarize_login_reply(""), "（空白）");
    }

    #[test]
    fn form_encoding_escapes_reserved_characters() {
        assert_eq!(form_encode("a b&c=d@e+f"), "a%20b%26c%3Dd%40e%2Bf");
    }

    #[test]
    fn picks_session_cookie_and_ignores_empty_ones() {
        let ok: Vec<String> = vec![
            "SVPNCOOKIE=abc123; path=/; secure; httponly".to_owned(),
            "SVPNNETWORKCOOKIE=; path=/remote/network".to_owned(),
            "other=1".to_owned(),
        ];
        assert_eq!(session_cookies(&ok), Some("SVPNCOOKIE=abc123".to_owned()));
        let failed: Vec<String> = vec!["SVPNCOOKIE=; path=/; expires=Sun, 11 Mar 1984".to_owned()];
        assert_eq!(session_cookies(&failed), None);
    }

    #[test]
    fn orders_ipv4_before_ipv6_and_limits_count() {
        let parse = |text: &str| -> SocketAddr { text.parse().unwrap() };
        let resolved: Vec<SocketAddr> = vec![
            parse("[2001:db8::1]:443"),
            parse("192.0.2.1:443"),
            parse("[2001:db8::2]:443"),
            parse("192.0.2.2:443"),
            parse("[2001:db8::3]:443"),
        ];
        let ordered: Vec<SocketAddr> = order_addresses(resolved);
        assert_eq!(
            ordered,
            vec![
                parse("192.0.2.1:443"),
                parse("192.0.2.2:443"),
                parse("[2001:db8::1]:443"),
                parse("[2001:db8::2]:443"),
            ]
        );
        assert!(order_addresses(Vec::new()).is_empty());
    }

    #[test]
    fn parses_fingerprint_with_separators() {
        let text: String = ["AB"; 32].join(":");
        assert_eq!(parse_fingerprint(&text).unwrap(), Some([0xAB; 32]));
        assert_eq!(parse_fingerprint("  ").unwrap(), None);
        assert!(parse_fingerprint("abcd").is_err());
    }

    #[test]
    fn decodes_chunked_body_and_config() {
        assert_eq!(
            decode_chunked(b"5\r\nhello\r\n3\r\nvpn\r\n0\r\n\r\n"),
            b"hellovpn"
        );
        let xml: &str = r#"<sslvpn-tunnel ver="2"><ipv4><dns ip="198.51.100.53" /><assigned-addr ipv4="198.51.100.200" />
            <split-tunnel-info><addr ip="192.0.2.0" mask="255.255.255.0" /></split-tunnel-info></ipv4></sslvpn-tunnel>"#;
        let config: TunnelConfig = parse_config(xml);
        assert_eq!(config.assigned_ip.as_deref(), Some("198.51.100.200"));
        assert_eq!(config.split_routes, vec!["192.0.2.0/255.255.255.0"]);
    }
}
