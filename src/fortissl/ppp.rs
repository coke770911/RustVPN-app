//! FortiGate SSL VPN 通道內的 PPP：封包框架、LCP 與 IPCP 協商。
//!
//! 這裡是純邏輯（不做 I/O）：`Ppp::handle` 吃進一個 PPP 封包，吐出要做的事（`PppEvent`）。
//!
//! 框架格式（每個 PPP 封包前面加 6 位元組）：
//! `[總長度 u16][0x50 0x50][PPP 長度 u16]`，其中總長度 = PPP 長度 + 6，皆為大端序。
//! PPP 封包本身從協定欄位開始（沒有 HDLC 的 `FF 03` 與 FCS）。

use std::net::Ipv4Addr;

pub const FRAME_HEADER_LEN: usize = 6;
const FRAME_MAGIC: [u8; 2] = [0x50, 0x50];
/// 與 openfortivpn 給 pppd 的設定一致。
pub const MRU: u16 = 1354;

const PROTO_IP: u16 = 0x0021;
const PROTO_IPCP: u16 = 0x8021;
const PROTO_LCP: u16 = 0xC021;

const CODE_CONFIGURE_REQUEST: u8 = 1;
const CODE_CONFIGURE_ACK: u8 = 2;
const CODE_CONFIGURE_NAK: u8 = 3;
const CODE_CONFIGURE_REJECT: u8 = 4;
const CODE_TERMINATE_REQUEST: u8 = 5;
const CODE_TERMINATE_ACK: u8 = 6;
const CODE_PROTOCOL_REJECT: u8 = 8;
const CODE_ECHO_REQUEST: u8 = 9;
const CODE_ECHO_REPLY: u8 = 10;

const LCP_OPT_MRU: u8 = 1;
const LCP_OPT_ASYNC_MAP: u8 = 2;
const LCP_OPT_MAGIC: u8 = 5;

const IPCP_OPT_ADDRESS: u8 = 3;
const IPCP_OPT_DNS1: u8 = 129;
const IPCP_OPT_DNS2: u8 = 131;

/// 把一個 PPP 封包包成通道框架。
pub fn encode_frame(ppp: &[u8]) -> Vec<u8> {
    let length: u16 = ppp.len() as u16;
    let total: u16 = length + FRAME_HEADER_LEN as u16;
    let mut frame: Vec<u8> = Vec::with_capacity(ppp.len() + FRAME_HEADER_LEN);
    frame.extend_from_slice(&total.to_be_bytes());
    frame.extend_from_slice(&FRAME_MAGIC);
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(ppp);
    frame
}

/// 解析框架標頭，回傳後面 PPP 封包的長度。
pub fn parse_frame_header(header: &[u8; FRAME_HEADER_LEN]) -> Result<usize, String> {
    let total: usize = usize::from(u16::from_be_bytes([header[0], header[1]]));
    let length: usize = usize::from(u16::from_be_bytes([header[4], header[5]]));
    if header[2..4] != FRAME_MAGIC || total != length + FRAME_HEADER_LEN {
        return Err(format!("通道框架格式錯誤：{header:02x?}"));
    }
    Ok(length)
}

/// 把一個 IPv4 封包包成 PPP 封包。
pub fn wrap_ip(packet: &[u8]) -> Vec<u8> {
    let mut ppp: Vec<u8> = Vec::with_capacity(packet.len() + 2);
    ppp.extend_from_slice(&PROTO_IP.to_be_bytes());
    ppp.extend_from_slice(packet);
    ppp
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PppEvent {
    /// 要送給對端的 PPP 封包。
    Send(Vec<u8>),
    /// IPCP 完成，取得伺服器分配的位址。
    Up { ip: Ipv4Addr, dns: Vec<Ipv4Addr> },
    /// 收到的 IPv4 封包。
    IpPacket(Vec<u8>),
    /// 對端回覆了我方的 Echo-Request（用來量測延遲）。
    EchoReply { id: u8 },
    /// 連線終止（值為原因）。
    Terminated(String),
}

type OptionList = Vec<(u8, Vec<u8>)>;

/// PPP 用戶端狀態機。
pub struct Ppp {
    magic: u32,
    next_id: u8,

    lcp_options: OptionList,
    lcp_request_id: u8,
    lcp_local_done: bool,
    lcp_peer_done: bool,

    ip: Ipv4Addr,
    dns: [Option<Ipv4Addr>; 2],
    ipcp_started: bool,
    ipcp_request_id: u8,
    ipcp_local_done: bool,
    ipcp_peer_done: bool,
    up: bool,
}

impl Ppp {
    pub fn new(magic: u32) -> Self {
        Self {
            magic,
            next_id: 1,
            lcp_options: vec![
                (LCP_OPT_MRU, MRU.to_be_bytes().to_vec()),
                (LCP_OPT_MAGIC, magic.to_be_bytes().to_vec()),
            ],
            lcp_request_id: 0,
            lcp_local_done: false,
            lcp_peer_done: false,
            ip: Ipv4Addr::UNSPECIFIED,
            dns: [Some(Ipv4Addr::UNSPECIFIED), Some(Ipv4Addr::UNSPECIFIED)],
            ipcp_started: false,
            ipcp_request_id: 0,
            ipcp_local_done: false,
            ipcp_peer_done: false,
            up: false,
        }
    }

    pub fn is_up(&self) -> bool {
        self.up
    }

    /// 開始協商：送出第一個 LCP Configure-Request。
    pub fn start(&mut self) -> Vec<u8> {
        self.lcp_request()
    }

    /// LCP Echo-Request，用來保活、偵測斷線與量測延遲。封包的第 4 個位元組是 Identifier。
    pub fn echo_request(&mut self) -> Vec<u8> {
        let id: u8 = self.take_id();
        control(PROTO_LCP, CODE_ECHO_REQUEST, id, &self.magic.to_be_bytes())
    }

    /// 結束連線時送出的 LCP Terminate-Request。
    pub fn terminate_request(&mut self) -> Vec<u8> {
        let id: u8 = self.take_id();
        control(PROTO_LCP, CODE_TERMINATE_REQUEST, id, b"user request")
    }

    /// 處理一個收到的 PPP 封包。
    pub fn handle(&mut self, packet: &[u8]) -> Vec<PppEvent> {
        let mut events: Vec<PppEvent> = Vec::new();
        // 協定欄位通常是 2 位元組；對端若啟用了協定欄位壓縮，第一個位元組為奇數時只有 1 位元組。
        let (protocol, body): (u16, &[u8]) = match packet {
            [first, rest @ ..] if first & 1 == 1 => (u16::from(*first), rest),
            [high, low, rest @ ..] => (u16::from_be_bytes([*high, *low]), rest),
            _ => return events,
        };
        match protocol {
            PROTO_LCP => self.handle_lcp(body, &mut events),
            PROTO_IPCP => self.handle_ipcp(body, &mut events),
            PROTO_IP => {
                if self.up {
                    events.push(PppEvent::IpPacket(body.to_vec()));
                }
            }
            other => {
                // 不支援的協定（IPv6CP、CCP…）：以 LCP Protocol-Reject 回絕。
                if self.lcp_opened() {
                    let mut data: Vec<u8> = other.to_be_bytes().to_vec();
                    data.extend_from_slice(&body[..body.len().min(usize::from(MRU) - 8)]);
                    let id: u8 = self.take_id();
                    events.push(PppEvent::Send(control(
                        PROTO_LCP,
                        CODE_PROTOCOL_REJECT,
                        id,
                        &data,
                    )));
                }
            }
        }
        events
    }

    fn lcp_opened(&self) -> bool {
        self.lcp_local_done && self.lcp_peer_done
    }

    fn take_id(&mut self) -> u8 {
        let id: u8 = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        id
    }

    fn lcp_request(&mut self) -> Vec<u8> {
        self.lcp_request_id = self.take_id();
        self.lcp_local_done = false;
        control(
            PROTO_LCP,
            CODE_CONFIGURE_REQUEST,
            self.lcp_request_id,
            &encode_options(&self.lcp_options),
        )
    }

    fn ipcp_request(&mut self) -> Vec<u8> {
        self.ipcp_started = true;
        self.ipcp_request_id = self.take_id();
        self.ipcp_local_done = false;
        let mut options: OptionList = vec![(IPCP_OPT_ADDRESS, self.ip.octets().to_vec())];
        for (kind, dns) in [IPCP_OPT_DNS1, IPCP_OPT_DNS2].into_iter().zip(self.dns) {
            if let Some(address) = dns {
                options.push((kind, address.octets().to_vec()));
            }
        }
        control(
            PROTO_IPCP,
            CODE_CONFIGURE_REQUEST,
            self.ipcp_request_id,
            &encode_options(&options),
        )
    }

    fn handle_lcp(&mut self, body: &[u8], events: &mut Vec<PppEvent>) {
        let Some((code, id, data)) = parse_control(body) else {
            return;
        };
        match code {
            CODE_CONFIGURE_REQUEST => {
                let Some(options) = parse_options(data) else {
                    return;
                };
                // 只接受 MRU、Async-Map、Magic-Number；其餘（認證、欄位壓縮…）一律回絕，
                // 這樣收送的封包格式固定，也不需要 PPP 層認證（認證已由 HTTPS 登入完成）。
                let rejected: OptionList = options
                    .iter()
                    .filter(|(kind, _)| {
                        !matches!(*kind, LCP_OPT_MRU | LCP_OPT_ASYNC_MAP | LCP_OPT_MAGIC)
                    })
                    .cloned()
                    .collect();
                if rejected.is_empty() {
                    self.lcp_peer_done = true;
                    events.push(PppEvent::Send(control(
                        PROTO_LCP,
                        CODE_CONFIGURE_ACK,
                        id,
                        data,
                    )));
                } else {
                    events.push(PppEvent::Send(control(
                        PROTO_LCP,
                        CODE_CONFIGURE_REJECT,
                        id,
                        &encode_options(&rejected),
                    )));
                }
            }
            CODE_CONFIGURE_ACK => {
                if id == self.lcp_request_id {
                    self.lcp_local_done = true;
                }
            }
            CODE_CONFIGURE_NAK => {
                // 對端建議了別的值：採用後重送。
                for (kind, value) in parse_options(data).unwrap_or_default() {
                    if let Some(option) = self.lcp_options.iter_mut().find(|(own, _)| *own == kind)
                    {
                        option.1 = value;
                    }
                }
                events.push(PppEvent::Send(self.lcp_request()));
            }
            CODE_CONFIGURE_REJECT => {
                let rejected: OptionList = parse_options(data).unwrap_or_default();
                self.lcp_options
                    .retain(|(own, _)| !rejected.iter().any(|(kind, _)| kind == own));
                events.push(PppEvent::Send(self.lcp_request()));
            }
            CODE_TERMINATE_REQUEST => {
                events.push(PppEvent::Send(control(
                    PROTO_LCP,
                    CODE_TERMINATE_ACK,
                    id,
                    &[],
                )));
                events.push(PppEvent::Terminated("伺服器終止了連線".to_owned()));
            }
            CODE_ECHO_REQUEST => {
                // 回覆內容：自己的 Magic-Number + 對方附帶的資料。
                let mut reply: Vec<u8> = self.magic.to_be_bytes().to_vec();
                reply.extend_from_slice(data.get(4..).unwrap_or_default());
                events.push(PppEvent::Send(control(
                    PROTO_LCP,
                    CODE_ECHO_REPLY,
                    id,
                    &reply,
                )));
            }
            CODE_ECHO_REPLY => events.push(PppEvent::EchoReply { id }),
            // Terminate-Ack、Code-Reject、Protocol-Reject、Discard-Request：不需處理。
            _ => {}
        }
        if self.lcp_opened() && !self.ipcp_started {
            events.push(PppEvent::Send(self.ipcp_request()));
        }
    }

    fn handle_ipcp(&mut self, body: &[u8], events: &mut Vec<PppEvent>) {
        let Some((code, id, data)) = parse_control(body) else {
            return;
        };
        match code {
            CODE_CONFIGURE_REQUEST => {
                let Some(options) = parse_options(data) else {
                    return;
                };
                // 對端只需告知它自己的位址；其餘選項（如 IP 壓縮）回絕。
                let rejected: OptionList = options
                    .iter()
                    .filter(|(kind, _)| *kind != IPCP_OPT_ADDRESS)
                    .cloned()
                    .collect();
                if rejected.is_empty() {
                    self.ipcp_peer_done = true;
                    events.push(PppEvent::Send(control(
                        PROTO_IPCP,
                        CODE_CONFIGURE_ACK,
                        id,
                        data,
                    )));
                } else {
                    events.push(PppEvent::Send(control(
                        PROTO_IPCP,
                        CODE_CONFIGURE_REJECT,
                        id,
                        &encode_options(&rejected),
                    )));
                }
            }
            CODE_CONFIGURE_ACK => {
                if id == self.ipcp_request_id {
                    self.ipcp_local_done = true;
                }
            }
            CODE_CONFIGURE_NAK => {
                // 我們送 0.0.0.0，伺服器用 Nak 告知實際分配的位址與 DNS。
                for (kind, value) in parse_options(data).unwrap_or_default() {
                    let Ok(octets) = <[u8; 4]>::try_from(value.as_slice()) else {
                        continue;
                    };
                    let address: Ipv4Addr = Ipv4Addr::from(octets);
                    match kind {
                        IPCP_OPT_ADDRESS => self.ip = address,
                        IPCP_OPT_DNS1 => self.dns[0] = Some(address),
                        IPCP_OPT_DNS2 => self.dns[1] = Some(address),
                        _ => {}
                    }
                }
                events.push(PppEvent::Send(self.ipcp_request()));
            }
            CODE_CONFIGURE_REJECT => {
                for (kind, _) in parse_options(data).unwrap_or_default() {
                    match kind {
                        IPCP_OPT_DNS1 => self.dns[0] = None,
                        IPCP_OPT_DNS2 => self.dns[1] = None,
                        IPCP_OPT_ADDRESS => {
                            events.push(PppEvent::Terminated("伺服器拒絕分配 IP 位址".to_owned()));
                            return;
                        }
                        _ => {}
                    }
                }
                events.push(PppEvent::Send(self.ipcp_request()));
            }
            CODE_TERMINATE_REQUEST => {
                events.push(PppEvent::Send(control(
                    PROTO_IPCP,
                    CODE_TERMINATE_ACK,
                    id,
                    &[],
                )));
                events.push(PppEvent::Terminated("伺服器終止了 IP 層連線".to_owned()));
            }
            _ => {}
        }
        if !self.up && self.ipcp_local_done && self.ipcp_peer_done {
            if self.ip.is_unspecified() {
                events.push(PppEvent::Terminated("伺服器沒有分配 IP 位址".to_owned()));
                return;
            }
            self.up = true;
            events.push(PppEvent::Up {
                ip: self.ip,
                dns: self
                    .dns
                    .into_iter()
                    .flatten()
                    .filter(|address| !address.is_unspecified())
                    .collect(),
            });
        }
    }
}

/// 組出控制封包：協定(2) + Code + Identifier + Length(2) + 資料。
fn control(protocol: u16, code: u8, id: u8, data: &[u8]) -> Vec<u8> {
    let length: u16 = (data.len() + 4) as u16;
    let mut packet: Vec<u8> = Vec::with_capacity(data.len() + 6);
    packet.extend_from_slice(&protocol.to_be_bytes());
    packet.push(code);
    packet.push(id);
    packet.extend_from_slice(&length.to_be_bytes());
    packet.extend_from_slice(data);
    packet
}

/// 拆出 (Code, Identifier, 資料)。
fn parse_control(body: &[u8]) -> Option<(u8, u8, &[u8])> {
    let [code, id, high, low, ..] = *body else {
        return None;
    };
    let length: usize = usize::from(u16::from_be_bytes([high, low]));
    let data: &[u8] = body.get(4..length)?;
    Some((code, id, data))
}

/// 選項格式：Type + Length（含前兩個位元組）+ 值。
fn parse_options(mut data: &[u8]) -> Option<OptionList> {
    let mut options: OptionList = Vec::new();
    while !data.is_empty() {
        let [kind, length, ..] = *data else {
            return None;
        };
        let length: usize = usize::from(length);
        if length < 2 {
            return None;
        }
        options.push((kind, data.get(2..length)?.to_vec()));
        data = &data[length..];
    }
    Some(options)
}

fn encode_options(options: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut data: Vec<u8> = Vec::new();
    for (kind, value) in options {
        data.push(*kind);
        data.push((value.len() + 2) as u8);
        data.extend_from_slice(value);
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(events: &[PppEvent]) -> Vec<&Vec<u8>> {
        events
            .iter()
            .filter_map(|event| match event {
                PppEvent::Send(packet) => Some(packet),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn frame_round_trip() {
        let frame: Vec<u8> = encode_frame(&[0xC0, 0x21, 1, 1, 0, 4]);
        assert_eq!(&frame[..6], &[0, 12, 0x50, 0x50, 0, 6]);
        let header: [u8; 6] = frame[..6].try_into().unwrap();
        assert_eq!(parse_frame_header(&header), Ok(6));
        assert!(parse_frame_header(b"HTTP/1").is_err());
    }

    /// 模擬 FortiGate：LCP 雙向協商 → IPCP 以 Nak 分配位址 → Up。
    #[test]
    fn negotiates_address_like_fortigate() {
        let mut ppp: Ppp = Ppp::new(0x1234_5678);
        let request: Vec<u8> = ppp.start();
        assert_eq!(&request[..4], &[0xC0, 0x21, CODE_CONFIGURE_REQUEST, 1]);

        // 對端的 LCP 請求帶有認證選項（type 3）→ 我方應回絕該選項。
        let peer_request: Vec<u8> = control(
            PROTO_LCP,
            CODE_CONFIGURE_REQUEST,
            7,
            &[1, 4, 0x05, 0x4A, 3, 4, 0xC0, 0x23, 5, 6, 9, 9, 9, 9],
        );
        let events: Vec<PppEvent> = ppp.handle(&peer_request);
        assert_eq!(sent(&events)[0][2], CODE_CONFIGURE_REJECT);
        assert_eq!(&sent(&events)[0][6..], &[3, 4, 0xC0, 0x23]);

        // 對端拿掉認證後重送 → Ack。
        let peer_request: Vec<u8> = control(
            PROTO_LCP,
            CODE_CONFIGURE_REQUEST,
            8,
            &[1, 4, 0x05, 0x4A, 5, 6, 9, 9, 9, 9],
        );
        let events: Vec<PppEvent> = ppp.handle(&peer_request);
        assert_eq!(sent(&events)[0][2], CODE_CONFIGURE_ACK);

        // 對端 Ack 我方的請求 → LCP 開啟，我方開始 IPCP（位址 0.0.0.0）。
        let events: Vec<PppEvent> =
            ppp.handle(&control(PROTO_LCP, CODE_CONFIGURE_ACK, 1, &request[6..]));
        let ipcp: &Vec<u8> = sent(&events)[0];
        assert_eq!(&ipcp[..3], &[0x80, 0x21, CODE_CONFIGURE_REQUEST]);
        assert_eq!(&ipcp[6..12], &[3, 6, 0, 0, 0, 0]);
        let ipcp_id: u8 = ipcp[3];

        // 對端告知它的位址 → Ack。
        let events: Vec<PppEvent> = ppp.handle(&control(
            PROTO_IPCP,
            CODE_CONFIGURE_REQUEST,
            1,
            &[3, 6, 198, 51, 100, 1],
        ));
        assert_eq!(sent(&events)[0][2], CODE_CONFIGURE_ACK);

        // 對端回絕第二個 DNS，再用 Nak 分配位址與 DNS。
        let events: Vec<PppEvent> = ppp.handle(&control(
            PROTO_IPCP,
            CODE_CONFIGURE_REJECT,
            ipcp_id,
            &[131, 6, 0, 0, 0, 0],
        ));
        let retry_id: u8 = sent(&events)[0][3];
        let events: Vec<PppEvent> = ppp.handle(&control(
            PROTO_IPCP,
            CODE_CONFIGURE_NAK,
            retry_id,
            &[3, 6, 198, 51, 100, 200, 129, 6, 198, 51, 100, 53],
        ));
        let final_request: &Vec<u8> = sent(&events)[0];
        assert_eq!(
            &final_request[6..],
            &[3, 6, 198, 51, 100, 200, 129, 6, 198, 51, 100, 53]
        );

        let events: Vec<PppEvent> = ppp.handle(&control(
            PROTO_IPCP,
            CODE_CONFIGURE_ACK,
            final_request[3],
            &final_request[6..],
        ));
        assert_eq!(
            events,
            vec![PppEvent::Up {
                ip: Ipv4Addr::new(198, 51, 100, 200),
                dns: vec![Ipv4Addr::new(198, 51, 100, 53)],
            }]
        );
        assert!(ppp.is_up());

        // Up 之後才轉交 IP 封包。
        let events: Vec<PppEvent> = ppp.handle(&wrap_ip(&[0x45, 0, 0, 20]));
        assert_eq!(events, vec![PppEvent::IpPacket(vec![0x45, 0, 0, 20])]);
    }

    #[test]
    fn replies_to_echo_and_rejects_unknown_protocol() {
        let mut ppp: Ppp = Ppp::new(0xAABB_CCDD);
        let request: Vec<u8> = ppp.start();
        ppp.handle(&control(
            PROTO_LCP,
            CODE_CONFIGURE_REQUEST,
            1,
            &[5, 6, 1, 2, 3, 4],
        ));
        ppp.handle(&control(PROTO_LCP, CODE_CONFIGURE_ACK, 1, &request[6..]));

        let events: Vec<PppEvent> =
            ppp.handle(&control(PROTO_LCP, CODE_ECHO_REQUEST, 42, &[1, 2, 3, 4]));
        assert_eq!(
            sent(&events)[0],
            &vec![
                0xC0,
                0x21,
                CODE_ECHO_REPLY,
                42,
                0,
                8,
                0xAA,
                0xBB,
                0xCC,
                0xDD
            ]
        );

        // 對端回覆我方的 Echo-Request → 回報 Identifier 供量測延遲
        let echo: Vec<u8> = ppp.echo_request();
        let events: Vec<PppEvent> =
            ppp.handle(&control(PROTO_LCP, CODE_ECHO_REPLY, echo[3], &[1, 2, 3, 4]));
        assert_eq!(events, vec![PppEvent::EchoReply { id: echo[3] }]);

        // IPv6CP（0x8057）→ Protocol-Reject
        let events: Vec<PppEvent> = ppp.handle(&[0x80, 0x57, 1, 1, 0, 4]);
        let reject: &Vec<u8> = sent(&events)[0];
        assert_eq!(reject[2], CODE_PROTOCOL_REJECT);
        assert_eq!(&reject[6..8], &[0x80, 0x57]);
    }
}
