use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use if_addrs::{IfAddr, get_if_addrs};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use tokio::net::UdpSocket;
use tokio::task::JoinSet;
use tokio::time::Instant;
use zeex_protocol::discovery::{
    DiscoveredPhoneEndpoint, MDNS_MULTICAST_V4, MDNS_PORT, ZEEX_DISCOVERY_MULTICAST_V4,
    ZEEX_DISCOVERY_PORT, decode_mdns_response, encode_mdns_ptr_query,
};

use crate::RemoteError;

const MAX_DISCOVERY_PACKET_BYTES: usize = 4096;
const MIN_DISCOVERY_TIMEOUT: Duration = Duration::from_millis(50);
const MAX_DISCOVERY_INTERFACES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LocalIpv4Interface {
    address: Ipv4Addr,
    prefix_len: u8,
    is_up: bool,
    is_loopback: bool,
    is_point_to_point: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProbeBinding {
    bind_ip: Ipv4Addr,
    multicast_if: Option<Ipv4Addr>,
    targets: Vec<SocketAddr>,
}

fn local_ipv4_interfaces() -> Vec<LocalIpv4Interface> {
    let Ok(interfaces) = get_if_addrs() else {
        return Vec::new();
    };
    interfaces
        .into_iter()
        .filter_map(|iface| {
            let is_up = iface.is_oper_up();
            let is_loopback = iface.is_loopback();
            let is_point_to_point = iface.is_p2p();
            match iface.addr {
                IfAddr::V4(v4) => Some(LocalIpv4Interface {
                    address: v4.ip,
                    prefix_len: v4.prefixlen.min(32),
                    is_up,
                    is_loopback: is_loopback || v4.ip.is_loopback(),
                    is_point_to_point,
                }),
                IfAddr::V6(_) => None,
            }
        })
        .collect()
}

#[must_use]
pub fn default_discovery_targets() -> [SocketAddr; 3] {
    [
        SocketAddr::new(IpAddr::V4(MDNS_MULTICAST_V4), MDNS_PORT),
        SocketAddr::new(IpAddr::V4(ZEEX_DISCOVERY_MULTICAST_V4), ZEEX_DISCOVERY_PORT),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), ZEEX_DISCOVERY_PORT),
    ]
}

pub async fn discover_lan_phones(
    timeout: Duration,
) -> Result<Vec<DiscoveredPhoneEndpoint>, RemoteError> {
    let targets = default_discovery_targets();
    discover_lan_phones_at(&targets, timeout).await
}

pub async fn discover_lan_phones_at(
    targets: &[SocketAddr],
    timeout: Duration,
) -> Result<Vec<DiscoveredPhoneEndpoint>, RemoteError> {
    let has_lan_target = targets.iter().any(is_lan_broadcast_or_multicast);
    let interfaces = if has_lan_target {
        local_ipv4_interfaces()
    } else {
        Vec::new()
    };
    let bindings = build_probe_bindings(&interfaces, targets);
    discover_with_bindings(&bindings, targets, timeout).await
}

fn is_lan_broadcast_or_multicast(addr: &SocketAddr) -> bool {
    addr.ip().is_multicast() || addr.ip() == IpAddr::V4(Ipv4Addr::BROADCAST)
}

fn interface_priority(ip: Ipv4Addr) -> u8 {
    if ip.is_private() {
        0
    } else if ip.is_link_local() {
        1
    } else {
        2
    }
}

fn select_discovery_interfaces(interfaces: &[LocalIpv4Interface]) -> Vec<LocalIpv4Interface> {
    let mut by_addr: BTreeMap<Ipv4Addr, LocalIpv4Interface> = BTreeMap::new();
    for &iface in interfaces {
        if !iface.is_up
            || iface.is_loopback
            || iface.is_point_to_point
            || iface.address.is_unspecified()
            || iface.address.is_multicast()
            || iface.address.is_broadcast()
        {
            continue;
        }
        by_addr
            .entry(iface.address)
            .and_modify(|existing| {
                if iface.prefix_len > existing.prefix_len && iface.prefix_len <= 32 {
                    *existing = iface;
                }
            })
            .or_insert(iface);
    }

    let mut selected: Vec<LocalIpv4Interface> = by_addr.into_values().collect();
    selected.sort_by_key(|iface| (interface_priority(iface.address), iface.address.octets()));
    selected.truncate(MAX_DISCOVERY_INTERFACES);
    selected
}

fn subnet_broadcast_v4(address: Ipv4Addr, prefix_len: u8) -> Option<Ipv4Addr> {
    if prefix_len == 0 || prefix_len >= 31 {
        return None;
    }
    let mask = !0_u32 << (32 - u32::from(prefix_len));
    let broadcast = Ipv4Addr::from(u32::from(address) | !mask);
    (broadcast != address && broadcast != Ipv4Addr::BROADCAST).then_some(broadcast)
}

fn build_probe_bindings(
    interfaces: &[LocalIpv4Interface],
    targets: &[SocketAddr],
) -> Vec<ProbeBinding> {
    let mut lan_targets = Vec::new();
    let mut unicast_targets = Vec::new();
    for &target in targets {
        if is_lan_broadcast_or_multicast(&target) {
            lan_targets.push(target);
        } else {
            unicast_targets.push(target);
        }
    }

    if lan_targets.is_empty() {
        return vec![ProbeBinding {
            bind_ip: Ipv4Addr::UNSPECIFIED,
            multicast_if: None,
            targets: unicast_targets,
        }];
    }

    let selected = select_discovery_interfaces(interfaces);
    let mut bindings = Vec::new();
    for iface in selected {
        let mut iface_targets = lan_targets.clone();
        if let Some(subnet_bcast) = subnet_broadcast_v4(iface.address, iface.prefix_len) {
            let bcast_target = SocketAddr::new(IpAddr::V4(subnet_bcast), ZEEX_DISCOVERY_PORT);
            if !iface_targets.contains(&bcast_target) {
                iface_targets.push(bcast_target);
            }
        }
        bindings.push(ProbeBinding {
            bind_ip: iface.address,
            multicast_if: Some(iface.address),
            targets: iface_targets,
        });
    }

    if bindings.is_empty() {
        bindings.push(ProbeBinding {
            bind_ip: Ipv4Addr::UNSPECIFIED,
            multicast_if: None,
            targets: lan_targets,
        });
    }

    if !unicast_targets.is_empty() {
        bindings.push(ProbeBinding {
            bind_ip: Ipv4Addr::UNSPECIFIED,
            multicast_if: None,
            targets: unicast_targets,
        });
    }

    bindings
}

fn open_probe_socket(binding: &ProbeBinding) -> std::io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_nonblocking(true)?;
    let _ = socket.set_broadcast(true);
    let local = SockAddr::from(SocketAddrV4::new(binding.bind_ip, 0));
    socket.bind(&local)?;
    if let Some(interface_ip) = binding.multicast_if {
        let _ = socket.set_multicast_if_v4(&interface_ip);
    }
    let std_socket: std::net::UdpSocket = socket.into();
    UdpSocket::from_std(std_socket)
}

async fn discover_with_bindings(
    bindings: &[ProbeBinding],
    fallback_targets: &[SocketAddr],
    timeout: Duration,
) -> Result<Vec<DiscoveredPhoneEndpoint>, RemoteError> {
    let effective_timeout = timeout.max(MIN_DISCOVERY_TIMEOUT);
    let mut opened = Vec::with_capacity(bindings.len());
    let mut last_error: Option<std::io::Error> = None;

    for binding in bindings {
        match open_probe_socket(binding) {
            Ok(socket) => opened.push((socket, binding.targets.clone())),
            Err(error) => last_error = Some(error),
        }
    }

    if opened.is_empty() {
        let wildcard = ProbeBinding {
            bind_ip: Ipv4Addr::UNSPECIFIED,
            multicast_if: None,
            targets: fallback_targets.to_vec(),
        };
        match open_probe_socket(&wildcard) {
            Ok(socket) => opened.push((socket, wildcard.targets)),
            Err(error) => {
                let detail = last_error.map_or_else(|| error.to_string(), |err| err.to_string());
                return Err(RemoteError::new(
                    "discovery_unavailable",
                    format!("cannot open local UDP socket for LAN discovery: {detail}"),
                ));
            }
        }
    }

    let query = encode_mdns_ptr_query();
    let started = Instant::now();
    let deadline = started + effective_timeout;
    let second_probe_at =
        (effective_timeout >= Duration::from_millis(300)).then(|| started + effective_timeout / 3);

    let mut tasks = JoinSet::new();
    for (socket, probe_targets) in opened {
        let probe_query = query.clone();
        tasks.spawn(async move {
            run_probe_socket(
                socket,
                &probe_query,
                &probe_targets,
                deadline,
                second_probe_at,
            )
            .await
        });
    }

    let mut found: BTreeMap<String, DiscoveredPhoneEndpoint> = BTreeMap::new();
    while let Some(joined) = tasks.join_next().await {
        if let Ok(endpoints) = joined {
            for endpoint in endpoints {
                merge_discovered(&mut found, endpoint);
            }
        }
    }

    let mut endpoints: Vec<DiscoveredPhoneEndpoint> = found.into_values().collect();
    endpoints.sort_by(|left, right| {
        left.device_name
            .to_lowercase()
            .cmp(&right.device_name.to_lowercase())
            .then_with(|| left.url.cmp(&right.url))
    });
    Ok(endpoints)
}

async fn run_probe_socket(
    socket: UdpSocket,
    query: &[u8],
    targets: &[SocketAddr],
    deadline: Instant,
    mut second_probe_at: Option<Instant>,
) -> Vec<DiscoveredPhoneEndpoint> {
    send_probes(&socket, query, targets).await;

    let mut collected = Vec::new();
    let mut buf = vec![0_u8; MAX_DISCOVERY_PACKET_BYTES];

    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let next_tick = second_probe_at.map_or(deadline, |probe| probe.min(deadline));
        let wait = next_tick.saturating_duration_since(now);
        match tokio::time::timeout(wait, socket.recv_from(&mut buf)).await {
            Ok(Ok((len, peer))) => {
                let packet = buf.get(..len).unwrap_or_default();
                collected.extend(decode_mdns_response(packet, Some(peer.ip())));
            }
            Ok(Err(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::Interrupted
                        | std::io::ErrorKind::WouldBlock
                ) => {}
            Ok(Err(_)) => break,
            Err(_) => {
                if let Some(probe_at) = second_probe_at
                    && Instant::now() >= probe_at
                {
                    second_probe_at = None;
                    send_probes(&socket, query, targets).await;
                }
            }
        }
    }

    collected
}

async fn send_probes(socket: &UdpSocket, query: &[u8], targets: &[SocketAddr]) {
    for &target in targets {
        let _ = socket.send_to(query, target).await;
    }
}

fn endpoint_dedup_key(endpoint: &DiscoveredPhoneEndpoint) -> String {
    if endpoint.instance_id.is_empty() || endpoint.instance_id == "zeex-phone" {
        endpoint.url.clone()
    } else {
        format!(
            "{}|{:?}|{}",
            endpoint.instance_id, endpoint.transport_mode, endpoint.port
        )
    }
}

fn merge_discovered(
    found: &mut BTreeMap<String, DiscoveredPhoneEndpoint>,
    candidate: DiscoveredPhoneEndpoint,
) {
    let key = endpoint_dedup_key(&candidate);
    match found.get_mut(&key) {
        Some(existing) => {
            if existing.device_name == "ZeEx Phone" && candidate.device_name != "ZeEx Phone" {
                existing.device_name = candidate.device_name;
            }
            for addr in candidate.addresses {
                if !existing.addresses.contains(&addr) {
                    existing.addresses.push(addr);
                }
            }
        }
        None => {
            found.insert(key, candidate);
        }
    }
}

#[cfg(test)]
mod tests {
    use zeex_core::TransportSecurityMode;
    use zeex_protocol::discovery::{
        DEFAULT_DISCOVERY_TTL_SECS, DiscoveryAdvertisement, encode_mdns_announcement,
        is_zeex_mdns_query,
    };

    use super::*;

    fn iface(address: Ipv4Addr, prefix_len: u8) -> LocalIpv4Interface {
        LocalIpv4Interface {
            address,
            prefix_len,
            is_up: true,
            is_loopback: false,
            is_point_to_point: false,
        }
    }

    #[test]
    fn adapter_selection_prioritizes_private_lan_computes_subnet_broadcast_and_filters_invalid() {
        let raw = vec![
            LocalIpv4Interface {
                address: Ipv4Addr::LOCALHOST,
                prefix_len: 8,
                is_up: true,
                is_loopback: true,
                is_point_to_point: false,
            },
            LocalIpv4Interface {
                address: Ipv4Addr::new(192, 168, 50, 10),
                prefix_len: 24,
                is_up: false,
                is_loopback: false,
                is_point_to_point: false,
            },
            LocalIpv4Interface {
                address: Ipv4Addr::new(10, 99, 0, 2),
                prefix_len: 32,
                is_up: true,
                is_loopback: false,
                is_point_to_point: true,
            },
            iface(Ipv4Addr::new(26, 79, 24, 38), 8),
            iface(Ipv4Addr::new(169, 254, 83, 107), 16),
            iface(Ipv4Addr::new(192, 168, 1, 71), 24),
            iface(Ipv4Addr::new(192, 168, 1, 71), 24),
            iface(Ipv4Addr::new(172, 28, 96, 1), 20),
        ];

        let selected = select_discovery_interfaces(&raw);
        let addrs: Vec<Ipv4Addr> = selected.iter().map(|item| item.address).collect();
        assert_eq!(
            addrs,
            vec![
                Ipv4Addr::new(172, 28, 96, 1),
                Ipv4Addr::new(192, 168, 1, 71),
                Ipv4Addr::new(169, 254, 83, 107),
                Ipv4Addr::new(26, 79, 24, 38),
            ]
        );

        let bindings = build_probe_bindings(&raw, &default_discovery_targets());
        assert_eq!(bindings.len(), 4);
        let eth = bindings
            .iter()
            .find(|b| b.bind_ip == Ipv4Addr::new(192, 168, 1, 71))
            .cloned();
        assert!(eth.is_some());
        let Some(eth) = eth else {
            return;
        };
        assert_eq!(eth.multicast_if, Some(Ipv4Addr::new(192, 168, 1, 71)));
        assert!(eth.targets.contains(&SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 255)),
            ZEEX_DISCOVERY_PORT,
        )));
        assert_eq!(
            subnet_broadcast_v4(Ipv4Addr::new(172, 28, 96, 1), 20),
            Some(Ipv4Addr::new(172, 28, 111, 255))
        );
        assert_eq!(
            subnet_broadcast_v4(Ipv4Addr::new(192, 168, 1, 71), 31),
            None
        );
        assert_eq!(
            subnet_broadcast_v4(Ipv4Addr::new(192, 168, 1, 71), 32),
            None
        );
        assert_eq!(subnet_broadcast_v4(Ipv4Addr::new(192, 168, 1, 71), 0), None);
    }

    #[test]
    fn merge_discovered_deduplicates_across_adapters_and_keeps_distinct_phones() {
        let mut found = BTreeMap::new();
        merge_discovered(
            &mut found,
            DiscoveredPhoneEndpoint {
                instance_id: String::from("zeex-abc123"),
                device_name: String::from("ZeEx Phone"),
                url: String::from("https://192.168.1.73:8443"),
                transport_mode: TransportSecurityMode::Tls,
                port: 8443,
                addresses: vec![String::from("192.168.1.73")],
            },
        );
        merge_discovered(
            &mut found,
            DiscoveredPhoneEndpoint {
                instance_id: String::from("zeex-abc123"),
                device_name: String::from("Galaxy A32"),
                url: String::from("https://192.168.1.73:8443"),
                transport_mode: TransportSecurityMode::Tls,
                port: 8443,
                addresses: vec![String::from("192.168.1.73"), String::from("fe80::1")],
            },
        );
        merge_discovered(
            &mut found,
            DiscoveredPhoneEndpoint {
                instance_id: String::from("zeex-other"),
                device_name: String::from("Pixel 8"),
                url: String::from("https://192.168.1.99:8443"),
                transport_mode: TransportSecurityMode::Tls,
                port: 8443,
                addresses: vec![String::from("192.168.1.99")],
            },
        );

        assert_eq!(found.len(), 2);
        let first = found
            .values()
            .find(|item| item.instance_id == "zeex-abc123");
        assert!(first.is_some());
        if let Some(phone) = first {
            assert_eq!(phone.device_name, "Galaxy A32");
            assert_eq!(
                phone.addresses,
                vec![String::from("192.168.1.73"), String::from("fe80::1")]
            );
        }
    }

    #[tokio::test]
    async fn discovery_returns_single_endpoint_with_duplicate_replies_and_unreachable_adapter()
    -> Result<(), Box<dyn std::error::Error>> {
        let responder =
            UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await?;
        let responder_addr = responder.local_addr()?;

        let ad = DiscoveryAdvertisement {
            instance_id: String::from("phone-multi-1"),
            device_name: String::from("Galaxy A32"),
            transport_mode: TransportSecurityMode::Tls,
            port: 8443,
            addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 73))],
        };
        let packet = encode_mdns_announcement(&ad, DEFAULT_DISCOVERY_TTL_SECS)
            .ok_or("failed to encode announcement")?;

        let server_task = tokio::spawn(async move {
            let mut buf = [0_u8; 1500];
            for _ in 0..6 {
                let Ok(Ok((len, peer))) =
                    tokio::time::timeout(Duration::from_millis(400), responder.recv_from(&mut buf))
                        .await
                else {
                    break;
                };
                if is_zeex_mdns_query(buf.get(..len).unwrap_or_default()) {
                    let _ = responder.send_to(&packet, peer).await;
                    let _ = responder.send_to(&packet, peer).await;
                }
            }
        });

        let dead_port = {
            let tmp = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await?;
            tmp.local_addr()?
        };

        let bindings = vec![
            ProbeBinding {
                bind_ip: Ipv4Addr::new(198, 51, 100, 1),
                multicast_if: Some(Ipv4Addr::new(198, 51, 100, 1)),
                targets: vec![responder_addr],
            },
            ProbeBinding {
                bind_ip: Ipv4Addr::LOCALHOST,
                multicast_if: Some(Ipv4Addr::LOCALHOST),
                targets: vec![dead_port, responder_addr],
            },
            ProbeBinding {
                bind_ip: Ipv4Addr::LOCALHOST,
                multicast_if: Some(Ipv4Addr::LOCALHOST),
                targets: vec![responder_addr],
            },
        ];

        let started = Instant::now();
        let discovered =
            discover_with_bindings(&bindings, &[responder_addr], Duration::from_millis(200))
                .await?;
        let elapsed = started.elapsed();
        let _ = server_task.await;

        assert!(elapsed < Duration::from_millis(900));
        assert_eq!(discovered.len(), 1);
        assert_eq!(
            discovered.first().map(|item| item.url.as_str()),
            Some("https://192.168.1.73:8443")
        );
        assert_eq!(
            discovered.first().map(|item| item.device_name.as_str()),
            Some("Galaxy A32")
        );
        Ok(())
    }
}
