use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zeex_core::TransportSecurityMode;

pub const MDNS_MULTICAST_V4: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const MDNS_PORT: u16 = 5353;
pub const ZEEX_DISCOVERY_MULTICAST_V4: Ipv4Addr = Ipv4Addr::new(239, 255, 90, 88);
pub const ZEEX_DISCOVERY_PORT: u16 = 48443;
pub const ZEEX_SERVICE_TYPE: &str = "_zeex._tcp.local";
pub const ZEEX_DISCOVERY_VERSION: &str = "2";
pub const DEFAULT_DISCOVERY_TTL_SECS: u32 = 60;

const DNS_HEADER_LEN: usize = 12;
const DNS_TYPE_A: u16 = 1;
const DNS_TYPE_PTR: u16 = 12;
const DNS_TYPE_TXT: u16 = 16;
const DNS_TYPE_AAAA: u16 = 28;
const DNS_TYPE_SRV: u16 = 33;
const DNS_TYPE_ANY: u16 = 255;
const DNS_CLASS_IN: u16 = 1;
const DNS_CLASS_IN_QU: u16 = 0x8001;
const DNS_CLASS_IN_FLUSH: u16 = 0x8001;
const MAX_DNS_NAME_JUMPS: usize = 16;
const MAX_DNS_NAME_LEN: usize = 255;
const MAX_DEVICE_NAME_LEN: usize = 64;
const MAX_DNS_RECORDS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryAdvertisement {
    pub instance_id: String,
    pub device_name: String,
    pub transport_mode: TransportSecurityMode,
    pub port: u16,
    pub addresses: Vec<IpAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredPhoneEndpoint {
    pub instance_id: String,
    pub device_name: String,
    pub url: String,
    pub transport_mode: TransportSecurityMode,
    pub port: u16,
    pub addresses: Vec<String>,
}

#[must_use]
pub fn is_local_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return true;
            }
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return mapped.is_loopback() || mapped.is_private() || mapped.is_link_local();
            }
            let first = v6.segments().first().copied().unwrap_or(0);
            (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

#[must_use]
pub fn sanitize_discovery_name(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_DEVICE_NAME_LEN)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[must_use]
pub fn sanitize_instance_label(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if (ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') && out.len() < 48 {
            out.push(ch);
        }
    }
    if out.is_empty() {
        String::from("zeex-phone")
    } else {
        out
    }
}

#[must_use]
pub fn format_endpoint_url(mode: TransportSecurityMode, ip: IpAddr, port: u16) -> String {
    let scheme = match mode {
        TransportSecurityMode::Tls => "https",
        TransportSecurityMode::HttpTrustedNetwork => "http",
    };
    match ip {
        IpAddr::V4(v4) => format!("{scheme}://{v4}:{port}"),
        IpAddr::V6(v6) => format!("{scheme}://[{v6}]:{port}"),
    }
}

#[must_use]
pub fn encode_mdns_ptr_query() -> Vec<u8> {
    let mut packet = Vec::with_capacity(64);
    packet.extend_from_slice(&[0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    write_dns_name(&mut packet, ZEEX_SERVICE_TYPE);
    packet.extend_from_slice(&DNS_TYPE_PTR.to_be_bytes());
    packet.extend_from_slice(&DNS_CLASS_IN_QU.to_be_bytes());
    packet
}

#[must_use]
pub fn is_zeex_mdns_query(packet: &[u8]) -> bool {
    if packet.len() < DNS_HEADER_LEN {
        return false;
    }
    let flags = read_u16(packet, 2).unwrap_or(0);
    if (flags & 0x8000) != 0 {
        return false;
    }
    let qdcount = usize::from(read_u16(packet, 4).unwrap_or(0)).min(MAX_DNS_RECORDS);
    let mut cursor = DNS_HEADER_LEN;
    for _ in 0..qdcount {
        let Some((name, next)) = read_dns_name(packet, cursor) else {
            return false;
        };
        let Some(qtype) = read_u16(packet, next) else {
            return false;
        };
        if read_u16(packet, next + 2).is_none() {
            return false;
        }
        cursor = next + 4;
        if name.eq_ignore_ascii_case(ZEEX_SERVICE_TYPE)
            && (qtype == DNS_TYPE_PTR || qtype == DNS_TYPE_ANY)
        {
            return true;
        }
    }
    false
}

#[must_use]
pub fn encode_mdns_announcement(ad: &DiscoveryAdvertisement, ttl_secs: u32) -> Option<Vec<u8>> {
    if ad.port == 0 {
        return None;
    }
    let addresses: Vec<IpAddr> = ad
        .addresses
        .iter()
        .copied()
        .filter(|ip| is_local_lan_ip(*ip))
        .collect();
    if addresses.is_empty() {
        return None;
    }

    let instance_label = sanitize_instance_label(&ad.instance_id);
    let device_name = sanitize_discovery_name(&ad.device_name, "ZeEx Phone");
    let instance_fqdn = format!("{instance_label}.{ZEEX_SERVICE_TYPE}");
    let host_fqdn = format!("{instance_label}.local");
    let mode_str = match ad.transport_mode {
        TransportSecurityMode::Tls => "tls",
        TransportSecurityMode::HttpTrustedNetwork => "http",
    };

    let answer_count = u16::try_from(3_usize.saturating_add(addresses.len())).ok()?;
    let mut packet = Vec::with_capacity(256);
    packet.extend_from_slice(&0_u16.to_be_bytes());
    packet.extend_from_slice(&0x8400_u16.to_be_bytes());
    packet.extend_from_slice(&0_u16.to_be_bytes());
    packet.extend_from_slice(&answer_count.to_be_bytes());
    packet.extend_from_slice(&0_u16.to_be_bytes());
    packet.extend_from_slice(&0_u16.to_be_bytes());

    let mut ptr_rdata = Vec::with_capacity(instance_fqdn.len() + 2);
    write_dns_name(&mut ptr_rdata, &instance_fqdn);
    write_rr(
        &mut packet,
        ZEEX_SERVICE_TYPE,
        DNS_TYPE_PTR,
        DNS_CLASS_IN,
        ttl_secs,
        &ptr_rdata,
    )?;

    let mut srv_rdata = Vec::with_capacity(host_fqdn.len() + 8);
    srv_rdata.extend_from_slice(&0_u16.to_be_bytes());
    srv_rdata.extend_from_slice(&0_u16.to_be_bytes());
    srv_rdata.extend_from_slice(&ad.port.to_be_bytes());
    write_dns_name(&mut srv_rdata, &host_fqdn);
    write_rr(
        &mut packet,
        &instance_fqdn,
        DNS_TYPE_SRV,
        DNS_CLASS_IN_FLUSH,
        ttl_secs,
        &srv_rdata,
    )?;

    let mut txt_rdata = Vec::new();
    for entry in [
        format!("v={ZEEX_DISCOVERY_VERSION}"),
        format!("id={instance_label}"),
        format!("name={device_name}"),
        format!("mode={mode_str}"),
    ] {
        write_txt_entry(&mut txt_rdata, &entry);
    }
    write_rr(
        &mut packet,
        &instance_fqdn,
        DNS_TYPE_TXT,
        DNS_CLASS_IN_FLUSH,
        ttl_secs,
        &txt_rdata,
    )?;

    for ip in addresses {
        match ip {
            IpAddr::V4(v4) => {
                write_rr(
                    &mut packet,
                    &host_fqdn,
                    DNS_TYPE_A,
                    DNS_CLASS_IN_FLUSH,
                    ttl_secs,
                    &v4.octets(),
                )?;
            }
            IpAddr::V6(v6) => {
                write_rr(
                    &mut packet,
                    &host_fqdn,
                    DNS_TYPE_AAAA,
                    DNS_CLASS_IN_FLUSH,
                    ttl_secs,
                    &v6.octets(),
                )?;
            }
        }
    }

    Some(packet)
}

#[derive(Default)]
struct ParsedInstance {
    port: Option<u16>,
    target: Option<String>,
    txt: BTreeMap<String, String>,
    alive: bool,
}

#[must_use]
pub fn decode_mdns_response(
    packet: &[u8],
    fallback_ip: Option<IpAddr>,
) -> Vec<DiscoveredPhoneEndpoint> {
    if packet.len() < DNS_HEADER_LEN {
        return Vec::new();
    }
    let flags = read_u16(packet, 2).unwrap_or(0);
    if (flags & 0x8000) == 0 {
        return Vec::new();
    }

    let qdcount = usize::from(read_u16(packet, 4).unwrap_or(0)).min(MAX_DNS_RECORDS);
    let answer_count = usize::from(read_u16(packet, 6).unwrap_or(0));
    let authority_count = usize::from(read_u16(packet, 8).unwrap_or(0));
    let additional_count = usize::from(read_u16(packet, 10).unwrap_or(0));
    let total_rrs = answer_count
        .saturating_add(authority_count)
        .saturating_add(additional_count)
        .min(MAX_DNS_RECORDS);

    let mut cursor = DNS_HEADER_LEN;
    for _ in 0..qdcount {
        let Some((_, next)) = read_dns_name(packet, cursor) else {
            return Vec::new();
        };
        if next.saturating_add(4) > packet.len() {
            return Vec::new();
        }
        cursor = next + 4;
    }

    let mut ptr_instances: Vec<String> = Vec::new();
    let mut instances: BTreeMap<String, ParsedInstance> = BTreeMap::new();
    let mut host_ips: BTreeMap<String, Vec<IpAddr>> = BTreeMap::new();

    for _ in 0..total_rrs {
        let Some((name, after_name)) = read_dns_name(packet, cursor) else {
            break;
        };
        let Some(rtype) = read_u16(packet, after_name) else {
            break;
        };
        let Some(ttl) = read_u32(packet, after_name + 4) else {
            break;
        };
        let Some(rdlen) = read_u16(packet, after_name + 8) else {
            break;
        };
        let rdata_start = after_name + 10;
        let rdata_end = rdata_start.saturating_add(usize::from(rdlen));
        if rdata_end > packet.len() {
            break;
        }
        let rdata = packet.get(rdata_start..rdata_end).unwrap_or_default();
        cursor = rdata_end;

        if ttl == 0 {
            continue;
        }
        let key = name.to_ascii_lowercase();
        match rtype {
            DNS_TYPE_PTR if key == ZEEX_SERVICE_TYPE => {
                if let Some((target, _)) = read_dns_name(packet, rdata_start) {
                    let lower = target.to_ascii_lowercase();
                    if lower.ends_with(&format!(".{ZEEX_SERVICE_TYPE}")) {
                        ptr_instances.push(target);
                    }
                }
            }
            DNS_TYPE_SRV if key.ends_with(&format!(".{ZEEX_SERVICE_TYPE}")) => {
                if let Some(port) = read_u16(rdata, 4)
                    && port > 0
                    && let Some((target, _)) = read_dns_name(packet, rdata_start + 6)
                {
                    let entry = instances.entry(key).or_default();
                    entry.port = Some(port);
                    entry.target = Some(target.to_ascii_lowercase());
                    entry.alive = true;
                }
            }
            DNS_TYPE_TXT if key.ends_with(&format!(".{ZEEX_SERVICE_TYPE}")) => {
                let entry = instances.entry(key).or_default();
                parse_txt_records(rdata, &mut entry.txt);
                entry.alive = true;
            }
            DNS_TYPE_A if rdata.len() == 4 => {
                let ip = IpAddr::V4(Ipv4Addr::new(
                    rdata.first().copied().unwrap_or(0),
                    rdata.get(1).copied().unwrap_or(0),
                    rdata.get(2).copied().unwrap_or(0),
                    rdata.get(3).copied().unwrap_or(0),
                ));
                if is_local_lan_ip(ip) {
                    host_ips.entry(key).or_default().push(ip);
                }
            }
            DNS_TYPE_AAAA if rdata.len() == 16 => {
                if let Ok(octets) = <[u8; 16]>::try_from(rdata) {
                    let ip = IpAddr::V6(Ipv6Addr::from(octets));
                    if is_local_lan_ip(ip) {
                        host_ips.entry(key).or_default().push(ip);
                    }
                }
            }
            _ => {}
        }
    }

    build_discovered_endpoints(ptr_instances, &instances, &host_ips, fallback_ip)
}

fn build_discovered_endpoints(
    ptr_instances: Vec<String>,
    instances: &BTreeMap<String, ParsedInstance>,
    host_ips: &BTreeMap<String, Vec<IpAddr>>,
    fallback_ip: Option<IpAddr>,
) -> Vec<DiscoveredPhoneEndpoint> {
    let mut keys: Vec<String> = ptr_instances
        .into_iter()
        .map(|name| name.to_ascii_lowercase())
        .collect();
    for key in instances.keys() {
        if !keys.contains(key) {
            keys.push(key.clone());
        }
    }

    let mut out = Vec::new();
    for instance_key in keys {
        let Some(info) = instances.get(&instance_key) else {
            continue;
        };
        if !info.alive {
            continue;
        }
        let Some(port) = info.port else {
            continue;
        };
        let mode = match info.txt.get("mode").map(String::as_str) {
            Some("http") => TransportSecurityMode::HttpTrustedNetwork,
            Some("tls") | None => TransportSecurityMode::Tls,
            Some(_) => continue,
        };
        if let Some(version) = info.txt.get("v")
            && version != ZEEX_DISCOVERY_VERSION
        {
            continue;
        }
        let mut ips = info
            .target
            .as_ref()
            .and_then(|target| host_ips.get(target))
            .cloned()
            .unwrap_or_default();
        if ips.is_empty()
            && let Some(ip) = fallback_ip
            && is_local_lan_ip(ip)
        {
            ips.push(ip);
        }
        ips.sort_by_key(|ip| match ip {
            IpAddr::V4(v4) if !v4.is_loopback() => (0_u8, ip.to_string()),
            IpAddr::V6(v6) if !v6.is_loopback() => (1_u8, ip.to_string()),
            IpAddr::V4(_) => (2_u8, ip.to_string()),
            IpAddr::V6(_) => (3_u8, ip.to_string()),
        });
        ips.dedup();
        let Some(&primary_ip) = ips.first() else {
            continue;
        };
        let fallback_label = instance_key
            .strip_suffix(&format!(".{ZEEX_SERVICE_TYPE}"))
            .unwrap_or("zeex-phone");
        let instance_id = info.txt.get("id").map_or_else(
            || sanitize_instance_label(fallback_label),
            |v| sanitize_instance_label(v),
        );
        let device_name = info.txt.get("name").map_or_else(
            || sanitize_discovery_name(fallback_label, "ZeEx Phone"),
            |v| sanitize_discovery_name(v, "ZeEx Phone"),
        );
        out.push(DiscoveredPhoneEndpoint {
            instance_id,
            device_name,
            url: format_endpoint_url(mode, primary_ip, port),
            transport_mode: mode,
            port,
            addresses: ips.into_iter().map(|ip| ip.to_string()).collect(),
        });
    }
    out
}

fn write_dns_name(buf: &mut Vec<u8>, name: &str) {
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() {
            continue;
        }
        let bytes = label.as_bytes();
        let len = bytes.len().min(63);
        if let Ok(len_u8) = u8::try_from(len) {
            buf.push(len_u8);
            buf.extend_from_slice(bytes.get(..len).unwrap_or_default());
        }
    }
    buf.push(0);
}

fn write_rr(
    buf: &mut Vec<u8>,
    name: &str,
    rtype: u16,
    rclass: u16,
    ttl: u32,
    rdata: &[u8],
) -> Option<()> {
    let rdlen = u16::try_from(rdata.len()).ok()?;
    write_dns_name(buf, name);
    buf.extend_from_slice(&rtype.to_be_bytes());
    buf.extend_from_slice(&rclass.to_be_bytes());
    buf.extend_from_slice(&ttl.to_be_bytes());
    buf.extend_from_slice(&rdlen.to_be_bytes());
    buf.extend_from_slice(rdata);
    Some(())
}

fn write_txt_entry(buf: &mut Vec<u8>, entry: &str) {
    let bytes = entry.as_bytes();
    let len = bytes.len().min(255);
    if let Ok(len_u8) = u8::try_from(len) {
        buf.push(len_u8);
        buf.extend_from_slice(bytes.get(..len).unwrap_or_default());
    }
}

fn parse_txt_records(rdata: &[u8], map: &mut BTreeMap<String, String>) {
    let mut cursor = 0_usize;
    while cursor < rdata.len() {
        let len = usize::from(rdata.get(cursor).copied().unwrap_or(0));
        cursor += 1;
        let end = cursor.saturating_add(len);
        if end > rdata.len() {
            break;
        }
        if let Ok(text) = std::str::from_utf8(rdata.get(cursor..end).unwrap_or_default())
            && let Some((key, value)) = text.split_once('=')
        {
            map.insert(key.to_ascii_lowercase(), value.to_owned());
        }
        cursor = end;
    }
}

fn read_u16(data: &[u8], offset: usize) -> Option<u16> {
    let hi = data.get(offset).copied()?;
    let lo = data.get(offset + 1).copied()?;
    Some(u16::from_be_bytes([hi, lo]))
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    let b0 = data.get(offset).copied()?;
    let b1 = data.get(offset + 1).copied()?;
    let b2 = data.get(offset + 2).copied()?;
    let b3 = data.get(offset + 3).copied()?;
    Some(u32::from_be_bytes([b0, b1, b2, b3]))
}

fn read_dns_name(packet: &[u8], start: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut cursor = start;
    let mut next_after = start;
    let mut jumped = false;
    let mut jumps = 0_usize;
    let mut total_len = 0_usize;

    loop {
        let len = packet.get(cursor).copied()?;
        if len == 0 {
            if !jumped {
                next_after = cursor + 1;
            }
            break;
        }
        if (len & 0xc0) == 0xc0 {
            let second = packet.get(cursor + 1).copied()?;
            let target = usize::from(u16::from_be_bytes([len & 0x3f, second]));
            if target >= packet.len() || jumps >= MAX_DNS_NAME_JUMPS {
                return None;
            }
            if !jumped {
                next_after = cursor + 2;
                jumped = true;
            }
            cursor = target;
            jumps += 1;
            continue;
        }
        if (len & 0xc0) != 0 {
            return None;
        }
        let label_len = usize::from(len);
        let label_start = cursor + 1;
        let label_end = label_start.saturating_add(label_len);
        let bytes = packet.get(label_start..label_end)?;
        let label = std::str::from_utf8(bytes).ok()?;
        total_len = total_len.saturating_add(label.len()).saturating_add(1);
        if total_len > MAX_DNS_NAME_LEN {
            return None;
        }
        labels.push(label.to_owned());
        cursor = label_end;
    }

    Some((labels.join("."), next_after))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mdns_query_and_announcement_roundtrip_for_tls_and_http() {
        let query = encode_mdns_ptr_query();
        assert!(is_zeex_mdns_query(&query));

        let ad = DiscoveryAdvertisement {
            instance_id: String::from("phone-abc123"),
            device_name: String::from("Galaxy A32"),
            transport_mode: TransportSecurityMode::Tls,
            port: 8443,
            addresses: vec![
                IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)),
                IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            ],
        };
        let packet = encode_mdns_announcement(&ad, DEFAULT_DISCOVERY_TTL_SECS);
        assert!(packet.is_some());
        if let Some(bytes) = packet {
            assert!(!is_zeex_mdns_query(&bytes));
            let decoded = decode_mdns_response(&bytes, None);
            assert_eq!(decoded.len(), 1);
            if let Some(first) = decoded.first() {
                assert_eq!(first.device_name, "Galaxy A32");
                assert_eq!(first.url, "https://192.168.1.42:8443");
                assert_eq!(first.transport_mode, TransportSecurityMode::Tls);
                assert_eq!(first.addresses, vec![String::from("192.168.1.42")]);
            }
        }

        let goodbye = encode_mdns_announcement(&ad, 0);
        assert!(goodbye.is_some());
        if let Some(bytes) = goodbye {
            assert_eq!(decode_mdns_response(&bytes, None), Vec::new());
        }

        let http_ad = DiscoveryAdvertisement {
            instance_id: String::from("phone-http"),
            device_name: String::from("Pixel 8"),
            transport_mode: TransportSecurityMode::HttpTrustedNetwork,
            port: 9090,
            addresses: vec![IpAddr::V6(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 10))],
        };
        if let Some(bytes) = encode_mdns_announcement(&http_ad, DEFAULT_DISCOVERY_TTL_SECS) {
            let decoded = decode_mdns_response(&bytes, None);
            assert_eq!(decoded.len(), 1);
            if let Some(first) = decoded.first() {
                assert_eq!(first.url, "http://[fd00::a]:9090");
                assert_eq!(
                    first.transport_mode,
                    TransportSecurityMode::HttpTrustedNetwork
                );
            }
        }
    }

    #[test]
    fn malformed_dns_pointer_loop_returns_empty_without_panicking() {
        let mut loop_packet = vec![0_u8; 16];
        if let Some(slot) = loop_packet.get_mut(2) {
            *slot = 0x84;
        }
        if let Some(slot) = loop_packet.get_mut(7) {
            *slot = 1;
        }
        if let Some(slot) = loop_packet.get_mut(12) {
            *slot = 0xc0;
        }
        if let Some(slot) = loop_packet.get_mut(13) {
            *slot = 0x0c;
        }
        assert_eq!(decode_mdns_response(&loop_packet, None), Vec::new());
        assert!(!is_zeex_mdns_query(&loop_packet));
    }
}
