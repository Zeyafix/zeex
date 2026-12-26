use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use tokio::net::UdpSocket;
use tokio::sync::{RwLock, oneshot};
use tokio::task::JoinHandle;
use zeex_protocol::discovery::{
    DEFAULT_DISCOVERY_TTL_SECS, DiscoveryAdvertisement, ZEEX_DISCOVERY_MULTICAST_V4,
    ZEEX_DISCOVERY_PORT, encode_mdns_announcement, is_zeex_mdns_query,
};

const MAX_UDP_QUERY_BYTES: usize = 1500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryConfig {
    Disabled,
    LanDefault,
    Custom(SocketAddr),
}

pub(crate) struct RunningDiscovery {
    local_addr: SocketAddr,
    advertisement: Arc<RwLock<Option<DiscoveryAdvertisement>>>,
    socket: Arc<UdpSocket>,
    multicast_target: Option<SocketAddr>,
    stop_tx: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl RunningDiscovery {
    pub(crate) async fn start(
        config: DiscoveryConfig,
        initial: DiscoveryAdvertisement,
    ) -> Option<Self> {
        let (bind_addr, join_multicast) = match config {
            DiscoveryConfig::Disabled => return None,
            DiscoveryConfig::LanDefault => (
                SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), ZEEX_DISCOVERY_PORT),
                true,
            ),
            DiscoveryConfig::Custom(addr) => (addr, false),
        };

        let socket = UdpSocket::bind(bind_addr).await.ok()?;
        let local_addr = socket.local_addr().ok()?;
        let mut multicast_target = None;
        if join_multicast {
            let _ = socket.join_multicast_v4(ZEEX_DISCOVERY_MULTICAST_V4, Ipv4Addr::UNSPECIFIED);
            let _ = socket.set_multicast_loop_v4(false);
            multicast_target = Some(SocketAddr::new(
                IpAddr::V4(ZEEX_DISCOVERY_MULTICAST_V4),
                ZEEX_DISCOVERY_PORT,
            ));
        }

        let socket = Arc::new(socket);
        let advertisement = Arc::new(RwLock::new(Some(initial.clone())));
        if let Some(target) = multicast_target
            && let Some(packet) = encode_mdns_announcement(&initial, DEFAULT_DISCOVERY_TTL_SECS)
        {
            let _ = socket.send_to(&packet, target).await;
        }

        let (stop_tx, mut stop_rx) = oneshot::channel();
        let worker_socket = Arc::clone(&socket);
        let worker_ad = Arc::clone(&advertisement);
        let task = tokio::spawn(async move {
            let mut buf = vec![0_u8; MAX_UDP_QUERY_BYTES];
            loop {
                tokio::select! {
                    biased;
                    _ = &mut stop_rx => break,
                    received = worker_socket.recv_from(&mut buf) => {
                        let Ok((len, peer)) = received else {
                            continue;
                        };
                        let packet = buf.get(..len).unwrap_or_default();
                        if !is_zeex_mdns_query(packet) {
                            continue;
                        }
                        let current = worker_ad.read().await.clone();
                        if let Some(ad) = current
                            && let Some(reply) =
                                encode_mdns_announcement(&ad, DEFAULT_DISCOVERY_TTL_SECS)
                        {
                            let _ = worker_socket.send_to(&reply, peer).await;
                        }
                    }
                }
            }
        });

        Some(Self {
            local_addr,
            advertisement,
            socket,
            multicast_target,
            stop_tx: Some(stop_tx),
            task,
        })
    }

    #[must_use]
    pub(crate) const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub(crate) async fn update(&self, next: DiscoveryAdvertisement) {
        let previous = {
            let mut slot = self.advertisement.write().await;
            slot.replace(next.clone())
        };
        if let Some(target) = self.multicast_target {
            if let Some(prev) = previous
                && (prev.addresses != next.addresses
                    || prev.port != next.port
                    || prev.transport_mode != next.transport_mode)
                && let Some(goodbye) = encode_mdns_announcement(&prev, 0)
            {
                let _ = self.socket.send_to(&goodbye, target).await;
            }
            if let Some(packet) = encode_mdns_announcement(&next, DEFAULT_DISCOVERY_TTL_SECS) {
                let _ = self.socket.send_to(&packet, target).await;
            }
        }
    }

    pub(crate) async fn stop(mut self) {
        let previous = self.advertisement.write().await.take();
        if let Some(target) = self.multicast_target
            && let Some(prev) = previous
            && let Some(goodbye) = encode_mdns_announcement(&prev, 0)
        {
            let _ = self.socket.send_to(&goodbye, target).await;
        }
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.task.await;
    }
}
