use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use http::{Request, StatusCode};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;
use zeex_core::TransportSecurityMode;

use crate::server::budget::HTTP1_MAX_BUF_BYTES;
use crate::server::guard::{ConnectionContext, json_error_response, validate_request_perimeter};
use crate::transport::PerimeterPolicy;

const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const GRACEFUL_CONNECTION_TIMEOUT: Duration = Duration::from_millis(50);
const CONNECTION_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug)]
pub(crate) struct ConnectionGroup {
    shutdown_tx: watch::Sender<bool>,
    active_count: Arc<AtomicUsize>,
    drained: Arc<Notify>,
}

impl ConnectionGroup {
    pub(crate) fn new() -> Self {
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            shutdown_tx,
            active_count: Arc::new(AtomicUsize::new(0)),
            drained: Arc::new(Notify::new()),
        }
    }

    fn subscribe(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    fn track(&self) -> ConnectionGuard {
        self.active_count.fetch_add(1, Ordering::AcqRel);
        ConnectionGuard {
            active_count: Arc::clone(&self.active_count),
            drained: Arc::clone(&self.drained),
        }
    }

    pub(crate) fn shutdown_now(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    pub(crate) async fn shutdown_and_wait(&self, timeout: Duration) {
        self.shutdown_now();
        let wait_future = async {
            loop {
                let notified = self.drained.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.active_count.load(Ordering::Acquire) == 0 {
                    break;
                }
                notified.await;
            }
        };
        let _ = tokio::time::timeout(timeout, wait_future).await;
    }
}

struct ConnectionGuard {
    active_count: Arc<AtomicUsize>,
    drained: Arc<Notify>,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        if self.active_count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.drained.notify_waiters();
        }
    }
}

#[derive(Clone)]
pub(crate) struct LiveTransportConfig {
    pub(crate) generation: u64,
    pub(crate) mode: TransportSecurityMode,
    pub(crate) tls_acceptor: Option<TlsAcceptor>,
    pub(crate) perimeter: PerimeterPolicy,
    pub(crate) connections: Arc<ConnectionGroup>,
}

pub(crate) struct RunningListener {
    bind_addr: SocketAddr,
    config_tx: watch::Sender<Arc<LiveTransportConfig>>,
    listener_shutdown_tx: watch::Sender<bool>,
    accept_task: Option<JoinHandle<()>>,
    reaper_task: Option<JoinHandle<()>>,
    next_generation: u64,
}

impl RunningListener {
    pub(crate) fn spawn(
        listener: TcpListener,
        initial_config: LiveTransportConfig,
        router: Router,
        connection_slots: Arc<Semaphore>,
        reaper_task: JoinHandle<()>,
    ) -> Result<Self, io::Error> {
        let bind_addr = listener.local_addr()?;
        let next_generation = initial_config.generation.saturating_add(1);
        let (config_tx, config_rx) = watch::channel(Arc::new(initial_config));
        let (listener_shutdown_tx, listener_shutdown_rx) = watch::channel(false);

        let accept_task = tokio::spawn(accept_loop(
            listener,
            config_rx,
            listener_shutdown_rx,
            router,
            connection_slots,
        ));

        Ok(Self {
            bind_addr,
            config_tx,
            listener_shutdown_tx,
            accept_task: Some(accept_task),
            reaper_task: Some(reaper_task),
            next_generation,
        })
    }

    pub(crate) const fn bind_addr(&self) -> SocketAddr {
        self.bind_addr
    }

    pub(crate) async fn reconfigure(
        &mut self,
        mode: TransportSecurityMode,
        tls_acceptor: Option<TlsAcceptor>,
        perimeter: PerimeterPolicy,
        drain_previous: bool,
    ) {
        let previous = Arc::clone(&self.config_tx.borrow());
        let (generation, connections) = if drain_previous {
            let next_generation = self.next_generation;
            self.next_generation = self.next_generation.saturating_add(1);
            (next_generation, Arc::new(ConnectionGroup::new()))
        } else {
            (previous.generation, Arc::clone(&previous.connections))
        };

        let next = Arc::new(LiveTransportConfig {
            generation,
            mode,
            tls_acceptor,
            perimeter,
            connections,
        });
        let _ = self.config_tx.send_replace(next);

        if drain_previous {
            previous
                .connections
                .shutdown_and_wait(CONNECTION_DRAIN_TIMEOUT)
                .await;
        }
    }

    pub(crate) async fn stop(mut self) {
        let _ = self.listener_shutdown_tx.send(true);
        let current = Arc::clone(&self.config_tx.borrow());
        current
            .connections
            .shutdown_and_wait(CONNECTION_DRAIN_TIMEOUT)
            .await;
        if let Some(task) = self.accept_task.take() {
            let _ = task.await;
        }
        if let Some(reaper) = self.reaper_task.take() {
            reaper.abort();
        }
    }
}

impl Drop for RunningListener {
    fn drop(&mut self) {
        let _ = self.listener_shutdown_tx.send(true);
        let current = Arc::clone(&self.config_tx.borrow());
        current.connections.shutdown_now();
        if let Some(task) = self.accept_task.take() {
            task.abort();
        }
        if let Some(reaper) = self.reaper_task.take() {
            reaper.abort();
        }
    }
}

async fn wait_for_flag(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

async fn accept_loop(
    listener: TcpListener,
    config_rx: watch::Receiver<Arc<LiveTransportConfig>>,
    mut shutdown_rx: watch::Receiver<bool>,
    router: Router,
    connection_slots: Arc<Semaphore>,
) {
    loop {
        let accepted = tokio::select! {
            biased;
            () = wait_for_flag(&mut shutdown_rx) => break,
            result = listener.accept() => result,
        };
        let Ok((stream, peer_addr)) = accepted else {
            continue;
        };
        let Ok(connection_permit) = Arc::clone(&connection_slots).try_acquire_owned() else {
            drop(stream);
            continue;
        };
        let _ = stream.set_nodelay(true);
        let config = Arc::clone(&config_rx.borrow());
        let connection_config_rx = config_rx.clone();
        let router_clone = router.clone();
        tokio::spawn(async move {
            serve_connection(
                stream,
                peer_addr,
                config,
                connection_config_rx,
                router_clone,
                connection_permit,
            )
            .await;
        });
    }
}

async fn serve_connection(
    stream: TcpStream,
    peer_addr: SocketAddr,
    config: Arc<LiveTransportConfig>,
    config_rx: watch::Receiver<Arc<LiveTransportConfig>>,
    router: Router,
    _connection_permit: OwnedSemaphorePermit,
) {
    let _guard = config.connections.track();
    let mut conn_shutdown_rx = config.connections.subscribe();
    if *conn_shutdown_rx.borrow() {
        return;
    }

    match config.mode {
        TransportSecurityMode::Tls => {
            let Some(acceptor) = config.tls_acceptor.clone() else {
                return;
            };
            let handshake = tokio::select! {
                biased;
                () = wait_for_flag(&mut conn_shutdown_rx) => return,
                result = tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)) => result,
            };
            let Ok(Ok(tls_stream)) = handshake else {
                return;
            };
            serve_http1_stream(
                tls_stream,
                peer_addr,
                config.generation,
                config.mode,
                config_rx,
                conn_shutdown_rx,
                router,
            )
            .await;
        }
        TransportSecurityMode::HttpTrustedNetwork => {
            serve_http1_stream(
                stream,
                peer_addr,
                config.generation,
                config.mode,
                config_rx,
                conn_shutdown_rx,
                router,
            )
            .await;
        }
    }
}

pub(crate) fn build_http1_server() -> http1::Builder {
    let mut builder = http1::Builder::new();
    builder.keep_alive(true).max_buf_size(HTTP1_MAX_BUF_BYTES);
    builder
}

async fn serve_http1_stream<S>(
    stream: S,
    peer_addr: SocketAddr,
    connection_generation: u64,
    connection_mode: TransportSecurityMode,
    config_rx: watch::Receiver<Arc<LiveTransportConfig>>,
    mut conn_shutdown_rx: watch::Receiver<bool>,
    router: Router,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = service_fn(move |request: Request<Incoming>| {
        let router = router.clone();
        let latest_config = Arc::clone(&config_rx.borrow());
        async move {
            if latest_config.generation != connection_generation
                || latest_config.mode != connection_mode
            {
                return Ok::<_, Infallible>(json_error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "transport_reconfigured",
                    String::from("transport mode changed; reconnect using the active transport"),
                ));
            }

            if let Err(violation) = validate_request_perimeter(
                request.headers(),
                &latest_config.perimeter,
                connection_mode,
            ) {
                return Ok(json_error_response(
                    StatusCode::FORBIDDEN,
                    "perimeter_violation",
                    violation.to_string(),
                ));
            }

            let mut axum_request = request.map(Body::new);
            axum_request.extensions_mut().insert(ConnectionContext {
                transport_mode: connection_mode,
                peer_addr,
            });

            let Ok(response) = router.oneshot(axum_request).await;
            Ok::<_, Infallible>(response)
        }
    });

    let connection = build_http1_server()
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades();
    tokio::pin!(connection);

    tokio::select! {
        biased;
        () = wait_for_flag(&mut conn_shutdown_rx) => {
            connection.as_mut().graceful_shutdown();
            let _ = tokio::time::timeout(GRACEFUL_CONNECTION_TIMEOUT, &mut connection).await;
        }
        _ = &mut connection => {}
    }
}
