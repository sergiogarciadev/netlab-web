use std::collections::VecDeque;
use std::net::Ipv4Addr;

use etherparse::{LinkHeader, NetHeaders, PacketHeaders, TransportHeader};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProtocolLayer {
    pub name: String,
    pub fields: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PacketSummary {
    pub src_mac: String,
    pub dst_mac: String,
    pub ethertype: String,
    pub src_ip: Option<String>,
    pub dst_ip: Option<String>,
    pub protocol: String,
    pub src_port: Option<u16>,
    pub dst_port: Option<u16>,
    pub info: String,
    pub layers: Vec<ProtocolLayer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedPacket {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub cable_id: String,
    pub from_node: String,
    pub from_port: String,
    pub to_node: String,
    pub to_port: String,
    pub length: usize,
    pub raw: Vec<u8>,
    pub summary: PacketSummary,
}

pub struct PacketTap {
    pub max_packets: usize,
    pub history: VecDeque<CapturedPacket>,
    pending_batch: Vec<CapturedPacket>,
    next_seq: u64,
}

impl Default for PacketTap {
    fn default() -> Self {
        Self::new(2000)
    }
}

impl PacketTap {
    pub fn new(max_packets: usize) -> Self {
        Self {
            max_packets,
            history: VecDeque::with_capacity(max_packets.min(256)),
            pending_batch: Vec::new(),
            next_seq: 1,
        }
    }

    pub fn record(
        &mut self,
        timestamp_ms: u64,
        cable_id: impl Into<String>,
        from_node: impl Into<String>,
        from_port: impl Into<String>,
        to_node: impl Into<String>,
        to_port: impl Into<String>,
        raw: &[u8],
    ) {
        let seq = self.next_seq;
        self.next_seq += 1;
        let summary = dissect_ethernet_frame(raw);
        let pkt = CapturedPacket {
            seq,
            timestamp_ms,
            cable_id: cable_id.into(),
            from_node: from_node.into(),
            from_port: from_port.into(),
            to_node: to_node.into(),
            to_port: to_port.into(),
            length: raw.len(),
            raw: raw.to_vec(),
            summary,
        };

        if self.history.len() >= self.max_packets {
            self.history.pop_front();
        }
        self.history.push_back(pkt.clone());
        self.pending_batch.push(pkt);
    }

    pub fn drain_batch(&mut self) -> Vec<CapturedPacket> {
        std::mem::take(&mut self.pending_batch)
    }

    pub fn clear(&mut self) {
        self.history.clear();
        self.pending_batch.clear();
    }

    /// Generate a standard Libpcap binary file (LINKTYPE_ETHERNET = 1).
    pub fn export_pcap(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(24 + self.history.len() * 96);
        // Global header (24 bytes, little-endian)
        out.extend_from_slice(&0xa1b2c3d4u32.to_le_bytes()); // magic_number
        out.extend_from_slice(&2u16.to_le_bytes()); // version_major
        out.extend_from_slice(&4u16.to_le_bytes()); // version_minor
        out.extend_from_slice(&0i32.to_le_bytes()); // thiszone
        out.extend_from_slice(&0u32.to_le_bytes()); // sigfigs
        out.extend_from_slice(&65535u32.to_le_bytes()); // snaplen
        out.extend_from_slice(&1u32.to_le_bytes()); // network (LINKTYPE_ETHERNET)

        for pkt in &self.history {
            let ts_sec = (pkt.timestamp_ms / 1000) as u32;
            let ts_usec = ((pkt.timestamp_ms % 1000) * 1000) as u32;
            let len = pkt.raw.len() as u32;
            out.extend_from_slice(&ts_sec.to_le_bytes());
            out.extend_from_slice(&ts_usec.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&pkt.raw);
        }
        out
    }
}

fn fmt_mac(m: &[u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        m[0], m[1], m[2], m[3], m[4], m[5]
    )
}

pub fn dissect_ethernet_frame(raw: &[u8]) -> PacketSummary {
    let mut layers = Vec::new();
    let mut src_mac = String::from("00:00:00:00:00:00");
    let mut dst_mac = String::from("00:00:00:00:00:00");
    let mut ethertype = String::from("0x0000");
    let mut src_ip: Option<String> = None;
    let mut dst_ip: Option<String> = None;
    let mut protocol = String::from("ETH");
    let mut src_port: Option<u16> = None;
    let mut dst_port: Option<u16> = None;
    let mut info = format!("Ethernet Frame ({} bytes)", raw.len());

    let Ok(parsed) = PacketHeaders::from_ethernet_slice(raw) else {
        return PacketSummary {
            src_mac,
            dst_mac,
            ethertype,
            src_ip,
            dst_ip,
            protocol,
            src_port,
            dst_port,
            info,
            layers,
        };
    };

    if let Some(LinkHeader::Ethernet2(eth)) = &parsed.link {
        src_mac = fmt_mac(&eth.source);
        dst_mac = fmt_mac(&eth.destination);
        ethertype = format!("0x{:04x}", u16::from(eth.ether_type));
        layers.push(ProtocolLayer {
            name: format!("Ethernet II, Src: {src_mac}, Dst: {dst_mac}"),
            fields: vec![
                ("Destination".into(), dst_mac.clone()),
                ("Source".into(), src_mac.clone()),
                ("Type".into(), ethertype.clone()),
            ],
        });
    }

    match &parsed.net {
        Some(NetHeaders::Arp(arp)) => {
            protocol = "ARP".into();
            let op_str = match arp.operation.0 {
                1 => "Request",
                2 => "Reply",
                _ => "Other",
            };
            let spa_bytes = arp.sender_protocol_addr();
            let spa = if spa_bytes.len() == 4 {
                Ipv4Addr::new(spa_bytes[0], spa_bytes[1], spa_bytes[2], spa_bytes[3]).to_string()
            } else {
                String::new()
            };
            let tpa_bytes = arp.target_protocol_addr();
            let tpa = if tpa_bytes.len() == 4 {
                Ipv4Addr::new(tpa_bytes[0], tpa_bytes[1], tpa_bytes[2], tpa_bytes[3]).to_string()
            } else {
                String::new()
            };
            src_ip = Some(spa.clone());
            dst_ip = Some(tpa.clone());
            info = if arp.operation.0 == 1 {
                format!("Who has {tpa}? Tell {spa}")
            } else {
                format!("{spa} is at {src_mac}")
            };
            layers.push(ProtocolLayer {
                name: format!("Address Resolution Protocol ({op_str})"),
                fields: vec![
                    ("Opcode".into(), format!("{} ({op_str})", arp.operation.0)),
                    ("Sender IP".into(), spa),
                    ("Target IP".into(), tpa),
                ],
            });
        }
        Some(NetHeaders::Ipv4(ip4, _)) => {
            protocol = "IPv4".into();
            let s = Ipv4Addr::from(ip4.source).to_string();
            let d = Ipv4Addr::from(ip4.destination).to_string();
            src_ip = Some(s.clone());
            dst_ip = Some(d.clone());
            layers.push(ProtocolLayer {
                name: format!("Internet Protocol Version 4, Src: {s}, Dst: {d}"),
                fields: vec![
                    ("Source Address".into(), s),
                    ("Destination Address".into(), d),
                    ("Time to Live".into(), ip4.time_to_live.to_string()),
                    ("Protocol".into(), format!("{:?}", ip4.protocol)),
                    ("Total Length".into(), ip4.total_len.to_string()),
                ],
            });
        }
        Some(NetHeaders::Ipv6(ip6, _)) => {
            protocol = "IPv6".into();
            let s = std::net::Ipv6Addr::from(ip6.source).to_string();
            let d = std::net::Ipv6Addr::from(ip6.destination).to_string();
            src_ip = Some(s.clone());
            dst_ip = Some(d.clone());
            layers.push(ProtocolLayer {
                name: format!("Internet Protocol Version 6, Src: {s}, Dst: {d}"),
                fields: vec![
                    ("Source Address".into(), s),
                    ("Destination Address".into(), d),
                    ("Hop Limit".into(), ip6.hop_limit.to_string()),
                ],
            });
        }
        _ => {}
    }

    let payload_slice = parsed.payload.slice();

    match &parsed.transport {
        Some(TransportHeader::Icmpv4(icmp)) => {
            protocol = "ICMP".into();
            let desc = match &icmp.icmp_type {
                etherparse::Icmpv4Type::EchoRequest(h) => {
                    format!("Echo (ping) request id=0x{:04x}, seq={}", h.id, h.seq)
                }
                etherparse::Icmpv4Type::EchoReply(h) => {
                    format!("Echo (ping) reply id=0x{:04x}, seq={}", h.id, h.seq)
                }
                etherparse::Icmpv4Type::TimeExceeded(_) => "Time-to-live exceeded".into(),
                etherparse::Icmpv4Type::DestinationUnreachable(_) => "Destination unreachable".into(),
                other => format!("{other:?}"),
            };
            info = desc.clone();
            layers.push(ProtocolLayer {
                name: "Internet Control Message Protocol".into(),
                fields: vec![
                    ("Type".into(), desc),
                    ("Checksum".into(), format!("0x{:04x}", icmp.checksum)),
                ],
            });
        }
        Some(TransportHeader::Icmpv6(icmp6)) => {
            protocol = "ICMPv6".into();
            info = format!("{:?}", icmp6.icmp_type);
            layers.push(ProtocolLayer {
                name: "Internet Control Message Protocol v6".into(),
                fields: vec![("Type".into(), info.clone())],
            });
        }
        Some(TransportHeader::Tcp(tcp)) => {
            protocol = "TCP".into();
            src_port = Some(tcp.source_port);
            dst_port = Some(tcp.destination_port);
            let mut flags = Vec::new();
            if tcp.syn { flags.push("SYN"); }
            if tcp.ack { flags.push("ACK"); }
            if tcp.fin { flags.push("FIN"); }
            if tcp.rst { flags.push("RST"); }
            if tcp.psh { flags.push("PSH"); }
            let flag_str = if flags.is_empty() {
                "NONE".into()
            } else {
                flags.join(", ")
            };
            info = format!(
                "{} -> {} [{}] Seq={} Ack={} Win={} Len={}",
                tcp.source_port,
                tcp.destination_port,
                flag_str,
                tcp.sequence_number,
                tcp.acknowledgment_number,
                tcp.window_size,
                payload_slice.len()
            );
            layers.push(ProtocolLayer {
                name: format!(
                    "Transmission Control Protocol, Src Port: {}, Dst Port: {}",
                    tcp.source_port, tcp.destination_port
                ),
                fields: vec![
                    ("Source Port".into(), tcp.source_port.to_string()),
                    ("Destination Port".into(), tcp.destination_port.to_string()),
                    ("Sequence Number".into(), tcp.sequence_number.to_string()),
                    ("Acknowledgment Number".into(), tcp.acknowledgment_number.to_string()),
                    ("Flags".into(), flag_str),
                    ("Window".into(), tcp.window_size.to_string()),
                ],
            });
            if !payload_slice.is_empty()
                && (tcp.source_port == 80
                    || tcp.destination_port == 80
                    || tcp.source_port == 8080
                    || tcp.destination_port == 8080)
            {
                let text = String::from_utf8_lossy(payload_slice);
                if text.starts_with("GET ")
                    || text.starts_with("POST ")
                    || text.starts_with("PUT ")
                    || text.starts_with("DELETE ")
                    || text.starts_with("HTTP/")
                {
                    protocol = "HTTP".into();
                    if let Some(first_line) = text.lines().next() {
                        info = first_line.trim().to_string();
                    }
                    layers.push(dissect_http_layer(&text));
                }
            } else if !payload_slice.is_empty()
                && (tcp.source_port == 2121 || tcp.destination_port == 2121)
            {
                protocol = "FILE".into();
                let text = String::from_utf8_lossy(payload_slice);
                if let Some(first_line) = text.lines().next() {
                    info = format!("FTP-Lite: {}", first_line.trim());
                }
                layers.push(dissect_file_layer(&text));
            } else if !payload_slice.is_empty()
                && (tcp.source_port == 25
                    || tcp.destination_port == 25
                    || tcp.source_port == 110
                    || tcp.destination_port == 110)
            {
                let is_smtp = tcp.source_port == 25 || tcp.destination_port == 25;
                protocol = if is_smtp { "SMTP".into() } else { "POP3".into() };
                let text = String::from_utf8_lossy(payload_slice);
                let (mail_info, mail_layer) = dissect_mail_layer(is_smtp, &text);
                info = mail_info;
                layers.push(mail_layer);
            }
        }
        Some(TransportHeader::Udp(udp)) => {
            protocol = "UDP".into();
            src_port = Some(udp.source_port);
            dst_port = Some(udp.destination_port);
            info = format!(
                "{} -> {} Len={}",
                udp.source_port,
                udp.destination_port,
                payload_slice.len()
            );
            layers.push(ProtocolLayer {
                name: format!(
                    "User Datagram Protocol, Src Port: {}, Dst Port: {}",
                    udp.source_port, udp.destination_port
                ),
                fields: vec![
                    ("Source Port".into(), udp.source_port.to_string()),
                    ("Destination Port".into(), udp.destination_port.to_string()),
                    ("Length".into(), udp.length.to_string()),
                ],
            });
            if udp.source_port == 53 || udp.destination_port == 53 {
                protocol = "DNS".into();
                if let Some((dns_info, dns_layer)) = dissect_dns_layer(payload_slice) {
                    info = dns_info;
                    layers.push(dns_layer);
                } else {
                    info = format!(
                        "DNS {} -> {} ({} bytes)",
                        udp.source_port,
                        udp.destination_port,
                        payload_slice.len()
                    );
                }
            } else if (udp.source_port == 67 && udp.destination_port == 68)
                || (udp.source_port == 68 && udp.destination_port == 67)
            {
                protocol = "DHCP".into();
                if let Some((dhcp_info, dhcp_layer)) = dissect_dhcp_layer(payload_slice) {
                    info = dhcp_info;
                    layers.push(dhcp_layer);
                } else {
                    info = format!(
                        "DHCP {} -> {} ({} bytes)",
                        udp.source_port,
                        udp.destination_port,
                        payload_slice.len()
                    );
                }
            }
        }
        _ => {}
    }

    let has_app_layer = matches!(
        protocol.as_str(),
        "HTTP" | "DNS" | "DHCP" | "FILE" | "SMTP" | "POP3"
    );
    if !payload_slice.is_empty() && !has_app_layer {
        let preview = String::from_utf8_lossy(&payload_slice[..payload_slice.len().min(80)]);
        layers.push(ProtocolLayer {
            name: format!("Application Payload ({} bytes)", payload_slice.len()),
            fields: vec![("Preview".into(), preview.to_string())],
        });
    }

    PacketSummary {
        src_mac,
        dst_mac,
        ethertype,
        src_ip,
        dst_ip,
        protocol,
        src_port,
        dst_port,
        info,
        layers,
    }
}

fn dissect_dhcp_layer(data: &[u8]) -> Option<(String, ProtocolLayer)> {
    if data.len() < 240 || data[236..240] != [99, 130, 83, 99] {
        return None;
    }
    let op = match data[0] {
        1 => "Boot Request (1)",
        2 => "Boot Reply (2)",
        _ => "Unknown",
    };
    let xid = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let flags = u16::from_be_bytes([data[10], data[11]]);
    let ciaddr = Ipv4Addr::new(data[12], data[13], data[14], data[15]);
    let yiaddr = Ipv4Addr::new(data[16], data[17], data[18], data[19]);
    let siaddr = Ipv4Addr::new(data[20], data[21], data[22], data[23]);
    let chaddr = format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        data[28], data[29], data[30], data[31], data[32], data[33]
    );

    let mut fields = vec![
        ("Message Type (Bootp)".into(), op.into()),
        ("Transaction ID".into(), format!("0x{xid:08x}")),
        (
            "Bootp Flags".into(),
            if (flags & 0x8000) != 0 {
                format!("0x{flags:04x} (Broadcast)")
            } else {
                format!("0x{flags:04x} (Unicast)")
            },
        ),
        ("Client IP (ciaddr)".into(), ciaddr.to_string()),
        ("Your IP (yiaddr)".into(), yiaddr.to_string()),
        ("Next Server IP (siaddr)".into(), siaddr.to_string()),
        ("Client MAC (chaddr)".into(), chaddr),
    ];

    let mut dhcp_msg_name = String::from("DHCP");
    let mut i = 240;
    while i < data.len() {
        let opt = data[i];
        if opt == 255 {
            break;
        }
        if opt == 0 {
            i += 1;
            continue;
        }
        if i + 1 >= data.len() {
            break;
        }
        let len = data[i + 1] as usize;
        if i + 2 + len > data.len() {
            break;
        }
        let val = &data[i + 2..i + 2 + len];
        match opt {
            53 if len >= 1 => {
                let name = match val[0] {
                    1 => "Discover (1)",
                    2 => "Offer (2)",
                    3 => "Request (3)",
                    4 => "Decline (4)",
                    5 => "ACK (5)",
                    6 => "NAK (6)",
                    7 => "Release (7)",
                    8 => "Inform (8)",
                    _ => "Unknown",
                };
                dhcp_msg_name = format!("DHCP {}", name.split(' ').next().unwrap_or(""));
                fields.push(("Option 53 (DHCP Message Type)".into(), name.into()));
            }
            1 if len == 4 => {
                let mask = Ipv4Addr::new(val[0], val[1], val[2], val[3]);
                fields.push(("Option 1 (Subnet Mask)".into(), mask.to_string()));
            }
            3 if len >= 4 => {
                let gw = Ipv4Addr::new(val[0], val[1], val[2], val[3]);
                fields.push(("Option 3 (Router)".into(), gw.to_string()));
            }
            6 if len >= 4 => {
                let dns = Ipv4Addr::new(val[0], val[1], val[2], val[3]);
                fields.push(("Option 6 (DNS Server)".into(), dns.to_string()));
            }
            50 if len == 4 => {
                let req = Ipv4Addr::new(val[0], val[1], val[2], val[3]);
                fields.push(("Option 50 (Requested IP)".into(), req.to_string()));
            }
            51 if len == 4 => {
                let lease = u32::from_be_bytes([val[0], val[1], val[2], val[3]]);
                fields.push(("Option 51 (Lease Time)".into(), format!("{lease}s")));
            }
            54 if len == 4 => {
                let sid = Ipv4Addr::new(val[0], val[1], val[2], val[3]);
                fields.push(("Option 54 (Server ID)".into(), sid.to_string()));
            }
            55 => {
                let list = val.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(", ");
                fields.push(("Option 55 (Param Request List)".into(), list));
            }
            _ => {
                fields.push((format!("Option {opt}"), format!("{len} bytes")));
            }
        }
        i += 2 + len;
    }

    let info = if !yiaddr.is_unspecified() {
        format!("{dhcp_msg_name} - Your IP {yiaddr} (xid=0x{xid:08x})")
    } else {
        format!("{dhcp_msg_name} (xid=0x{xid:08x})")
    };

    Some((
        info,
        ProtocolLayer {
            name: format!("Dynamic Host Configuration Protocol ({dhcp_msg_name})"),
            fields,
        },
    ))
}

fn dissect_dns_layer(data: &[u8]) -> Option<(String, ProtocolLayer)> {
    if data.len() < 12 {
        return None;
    }
    let txid = u16::from_be_bytes([data[0], data[1]]);
    let flags = u16::from_be_bytes([data[2], data[3]]);
    let is_response = (flags & 0x8000) != 0;
    let rcode = flags & 0x000f;
    let qdcount = u16::from_be_bytes([data[4], data[5]]);
    let ancount = u16::from_be_bytes([data[6], data[7]]);

    let mut idx = 12;
    let mut labels = Vec::new();
    while idx < data.len() {
        let len = data[idx] as usize;
        idx += 1;
        if len == 0 {
            break;
        }
        if idx + len > data.len() {
            break;
        }
        labels.push(String::from_utf8_lossy(&data[idx..idx + len]).to_string());
        idx += len;
    }
    let qname = if labels.is_empty() {
        "<root>".to_string()
    } else {
        labels.join(".")
    };
    let qtype = if idx + 2 <= data.len() {
        match u16::from_be_bytes([data[idx], data[idx + 1]]) {
            1 => "A",
            5 => "CNAME",
            28 => "AAAA",
            other => {
                let _ = other;
                "OTHER"
            }
        }
    } else {
        "A"
    };

    let mut fields = vec![
        ("Transaction ID".into(), format!("0x{txid:04x}")),
        (
            "Type".into(),
            if is_response {
                "Response (1)".into()
            } else {
                "Query (0)".into()
            },
        ),
        (
            "Reply Code".into(),
            match rcode {
                0 => "No error (0)".into(),
                3 => "Non-existent domain / NXDOMAIN (3)".into(),
                other => format!("RCODE {other}"),
            },
        ),
        ("Questions".into(), qdcount.to_string()),
        ("Answers".into(), ancount.to_string()),
        ("Query Name".into(), qname.clone()),
        ("Query Type".into(), qtype.into()),
    ];

    let mut answer_ip = None;
    if is_response && ancount > 0 && data.len() >= 16 {
        let len = data.len();
        let ip = Ipv4Addr::new(data[len - 4], data[len - 3], data[len - 2], data[len - 1]);
        answer_ip = Some(ip);
        fields.push(("Answer Address".into(), ip.to_string()));
    }

    let info = if is_response {
        match answer_ip {
            Some(ip) => format!("Standard query response {qtype} {qname} -> {ip}"),
            None => format!("Standard query response {qtype} {qname} (NXDOMAIN)"),
        }
    } else {
        format!("Standard query {qtype} {qname}")
    };

    Some((
        info,
        ProtocolLayer {
            name: format!(
                "Domain Name System ({})",
                if is_response { "response" } else { "query" }
            ),
            fields,
        },
    ))
}

fn dissect_http_layer(text: &str) -> ProtocolLayer {
    let mut parts = text.splitn(2, "\r\n\r\n");
    let head = parts.next().unwrap_or(text);
    let body = parts.next().unwrap_or("");
    let mut lines = head.lines();
    let start_line = lines.next().unwrap_or("").trim().to_string();

    let mut fields = vec![("Start Line".into(), start_line.clone())];
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            fields.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    if !body.is_empty() {
        let preview = &body[..body.len().min(200)];
        fields.push(("Body".into(), preview.to_string()));
    }

    ProtocolLayer {
        name: format!("Hypertext Transfer Protocol ({start_line})"),
        fields,
    }
}

fn dissect_file_layer(text: &str) -> ProtocolLayer {
    let mut lines = text.splitn(2, '\n');
    let cmd_line = lines.next().unwrap_or("").trim().to_string();
    let body = lines.next().unwrap_or("");
    let mut fields = vec![("Command / Status".into(), cmd_line.clone())];
    if !body.is_empty() {
        fields.push((
            "Payload".into(),
            body[..body.len().min(200)].to_string(),
        ));
    }
    ProtocolLayer {
        name: format!("File Transfer (FTP-Lite: {cmd_line})"),
        fields,
    }
}

fn dissect_mail_layer(is_smtp: bool, text: &str) -> (String, ProtocolLayer) {
    let trimmed = text.trim();
    if is_smtp {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            let from = val.get("from").and_then(|v| v.as_str()).unwrap_or("");
            let to = val.get("to").and_then(|v| v.as_str()).unwrap_or("");
            let subject = val.get("subject").and_then(|v| v.as_str()).unwrap_or("");
            let body = val.get("body").and_then(|v| v.as_str()).unwrap_or("");
            return (
                format!("SMTP MAIL {from} -> {to} ({subject})"),
                ProtocolLayer {
                    name: "Simple Mail Transfer Protocol (SMTP-Lite)".into(),
                    fields: vec![
                        ("From".into(), from.into()),
                        ("To".into(), to.into()),
                        ("Subject".into(), subject.into()),
                        ("Body".into(), body[..body.len().min(200)].into()),
                    ],
                },
            );
        }
        return (
            format!("SMTP: {trimmed}"),
            ProtocolLayer {
                name: "Simple Mail Transfer Protocol (SMTP-Lite)".into(),
                fields: vec![("Response".into(), trimmed.into())],
            },
        );
    }

    if let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(trimmed) {
        return (
            format!("POP3: {} message(s)", arr.len()),
            ProtocolLayer {
                name: "Post Office Protocol v3 (POP3-Lite)".into(),
                fields: vec![
                    ("Message Count".into(), arr.len().to_string()),
                    ("Data".into(), trimmed[..trimmed.len().min(200)].into()),
                ],
            },
        );
    }
    (
        format!("POP3: RETR {trimmed}"),
        ProtocolLayer {
            name: "Post Office Protocol v3 (POP3-Lite)".into(),
            fields: vec![("Mailbox".into(), trimmed.into())],
        },
    )
}
