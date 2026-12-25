use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::time::Instant;
use zeex_protocol::discovery::{
    DiscoveredPhoneEndpoint, MDNS_MULTICAST_V4, MDNS_PORT, ZEEX_DISCOVERY_MULTICAST_V4,
    ZEEX_DISCOVERY_PORT, decode_mdns_response, encode_mdns_ptr_query,
};

use crate::RemoteError;

const MAX_DISCOVERY_PACKET_BYTES: usize = 4096;
const MIN_DISCOVERY_TIMEOUT: Duration = Duration::from_millis(50);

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
    let effective_timeout = timeout.max(MIN_DISCOVERY_TIMEOUT);
    let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
        .await
        .map_err(|error| {
            RemoteError::new(
                "discovery_unavailable",
                format!("cannot open local UDP socket for LAN discovery: {error}"),
            )
        })?;
    let _ = socket.set_broadcast(true);

    let query = encode_mdns_ptr_query();
    send_probes(&socket, &query, targets).await;

    let started = Instant::now();
    let deadline = started + effective_timeout;
    let mut second_probe_at =
        (effective_timeout >= Duration::from_millis(300)).then(|| started + effective_timeout / 3);
    let mut found: BTreeMap<String, DiscoveredPhoneEndpoint> = BTreeMap::new();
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
                for endpoint in decode_mdns_response(packet, Some(peer.ip())) {
                    merge_discovered(&mut found, endpoint);
                }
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
                    send_probes(&socket, &query, targets).await;
                }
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

async fn send_probes(socket: &UdpSocket, query: &[u8], targets: &[SocketAddr]) {
    for &target in targets {
        let _ = socket.send_to(query, target).await;
    }
}

fn merge_discovered(
    found: &mut BTreeMap<String, DiscoveredPhoneEndpoint>,
    candidate: DiscoveredPhoneEndpoint,
) {
    match found.get_mut(&candidate.url) {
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
            found.insert(candidate.url.clone(), candidate);
        }
    }
}
