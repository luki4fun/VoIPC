//! The relay's listeners: the TCP port, where each connection is admitted, takes its TLS and
//! goes by ALPN to the web page or the tunnel, and the QUIC endpoint beside it.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tracing::{debug, error, info, warn};

use crate::config::ServerConfig;
use crate::state::ServerState;
use crate::tls::Tls;
use crate::{bans, shutdown, tickers, tunnel, update, web, ConnLimits};

/// Both listeners bound, then connections taken until a stop signal or an update: the version
/// to restart into, when it was an update.
pub(super) async fn serve(
    config: &ServerConfig,
    state: &Arc<ServerState>,
    tls: Tls,
    update_paths: Option<&update::Paths>,
) -> Result<Option<String>> {
    // Bind TCP listener
    let tcp_addr = config.bind_addr(config.tcp_port)?;
    let tcp_listener = TcpListener::bind(tcp_addr)
        .await
        .with_context(|| format!("failed to bind TCP on {tcp_addr}"))?;

    info!("TCP listener bound on {}:{}", config.host, config.tcp_port);

    let limits = state.limits.clone();

    // The QUIC endpoint every client connects to, plus the page's /wt.json data
    let web = web::WebTransport::bind(config, tls.certs, tls.key)?;
    let wt_info = web.info();
    tokio::spawn(web.run(state.clone(), limits.clone()));
    info!(
        "QUIC endpoint bound on UDP {}:{} (web client at https://{}:{}/)",
        config.host, config.udp_port, config.host, config.tcp_port
    );
    tickers::last_minute(state, config.udp_port);
    if config.tcp_fallback {
        info!(
            "TCP fallback on: clients that cannot reach UDP {} tunnel through TCP {}",
            config.udp_port, config.tcp_port
        );
    }

    // TCP accept loop with connection limits
    info!("server ready, accepting connections");
    update::ready();
    let mut update_rx = update::watch(&config.update, update_paths, state);
    let mut updating_to = None;
    let shutdown = shutdown::signal();
    tokio::pin!(shutdown);

    let accept = Accept {
        tls_acceptor: tls.acceptor,
        wt_info,
        state: state.clone(),
        limits,
    };
    // Tries that failed in this shortage, and when the last did
    let mut failed = 0u32;
    let mut failed_at = Instant::now();
    loop {
        let accept_result = tokio::select! {
            result = tcp_listener.accept() => result,
            _ = &mut shutdown => {
                info!("shutdown signal received, stopping accept loop");
                break;
            }
            Some(version) = update_rx.recv() => {
                updating_to = Some(version);
                break;
            }
        };

        let (tcp_stream, peer_addr) = match accept_result {
            Ok(result) => result,
            Err(e) => {
                // Out of file handles the next try fails at once too, and the connection waits
                // in the kernel: said once, and no loop at full speed beside the voice
                if failed == 0 {
                    error!("TCP accept error: {e}; trying again every 100 ms");
                }
                failed = failed.saturating_add(1);
                failed_at = Instant::now();
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        // One handle freed takes one connection and the next try fails again: the shortage is
        // over once none failed for a while
        if failed > 0 && failed_at.elapsed() >= Duration::from_secs(10) {
            info!(failed, "TCP connections are accepted again");
            failed = 0;
        }
        accept.connection(tcp_stream, peer_addr);
    }
    Ok(updating_to)
}

/// What each accepted connection takes a clone of.
struct Accept {
    tls_acceptor: TlsAcceptor,
    wt_info: Arc<web::WtInfo>,
    state: Arc<ServerState>,
    limits: Arc<ConnLimits>,
}

impl Accept {
    /// One TCP connection: refused when its address is banned or over its limits, else its TLS
    /// taken in a task of its own and handed by ALPN to the web page (h2) or the tunnel
    /// (http/1.1).
    fn connection(&self, tcp_stream: TcpStream, peer_addr: SocketAddr) {
        let Accept {
            tls_acceptor,
            wt_info,
            state,
            limits,
        } = self;
        let peer_ip = peer_addr.ip();

        if bans::refused_at_accept(state, peer_ip) {
            limits.count("refused", "banned");
            debug!(peer = %peer_addr, "rejecting connection: banned");
            drop(tcp_stream);
            return;
        }

        let slot = match limits.acquire_slot(peer_ip) {
            Ok(slot) => slot,
            Err(reason) => {
                debug!(peer = %peer_addr, "rejecting connection: {reason}");
                drop(tcp_stream);
                return;
            }
        };

        // Set TCP keepalive to detect dead connections within ~25 seconds
        {
            let sock_ref = socket2::SockRef::from(&tcp_stream);
            let keepalive = socket2::TcpKeepalive::new()
                .with_time(Duration::from_secs(10))
                .with_interval(Duration::from_secs(5))
                .with_retries(3);
            if let Err(e) = sock_ref.set_tcp_keepalive(&keepalive) {
                warn!(peer = %peer_addr, "failed to set TCP keepalive: {}", e);
            }
        }

        let tls_acceptor = tls_acceptor.clone();
        let wt_info = wt_info.clone();
        let http_state = state.clone();
        let http_limits = limits.clone();

        tokio::spawn(async move {
            let _slot = slot;
            // The 5 s auth timeout only starts after TLS completes; without a
            // deadline here an idle TCP socket (no ClientHello) holds one of
            // the 256 slots forever.
            match tokio::time::timeout(Duration::from_secs(10), tls_acceptor.accept(tcp_stream))
                .await
            {
                Ok(Ok(tls_stream)) => match tls_stream.get_ref().1.alpn_protocol() {
                    Some(b"h2") => web::serve_h2(tls_stream, wt_info, http_state, peer_addr).await,
                    // A native client's files, or the TCP fallback
                    Some(b"http/1.1") => {
                        tunnel::tune(tls_stream.get_ref().0, peer_addr);
                        let binding = web::tls_binding(tls_stream.get_ref().1);
                        tunnel::serve(tls_stream, http_state, peer_addr, binding).await;
                    }
                    _ => debug!(peer = %peer_addr, "no ALPN (a pre-0.5 client?), closing"),
                },
                Ok(Err(e)) => {
                    // Browsers open speculative connections and drop them
                    // without a ClientHello; that is normal traffic, not an error.
                    if e.kind() == std::io::ErrorKind::UnexpectedEof {
                        debug!(peer = %peer_addr, "TLS handshake aborted by peer");
                    } else {
                        debug!(peer = %peer_addr, "TLS handshake failed: {}", e);
                    }
                }
                Err(_) => {
                    http_limits.count("setup failed", "TLS handshake timed out");
                    debug!(peer = %peer_addr, "TLS handshake timed out");
                }
            }
        });
    }
}
