//! WebTransport sessions and the registry of who may open one, and in which role.

use super::*;

/// Where a client opens its session.
pub(super) const SESSION_PATH: &str = "/voipc";

/// A QUIC endpoint: the relay's, which all clients connect to, or an edge's,
/// which its viewers do (`Role`).
pub struct WebTransport {
    endpoint: Endpoint<Server>,
    picker: Arc<CertPicker>,
    sans: Vec<String>,
    info: Arc<WtInfo>,
    /// The browser certificate's SHA-256, then the one before it (`cert_hashes`).
    hashes: watch::Sender<Vec<[u8; 32]>>,
    /// `SESSION_SETUP`; a test shortens it.
    pub(super) setup_time: Duration,
}

/// What an endpoint is for, which sets what a peer may open and send on it.
#[derive(Clone, Copy)]
pub(crate) enum Role {
    /// The relay's: every client's session, sharers' video in and viewers'
    /// out.
    Relay,
    /// An edge's, for its viewers (`pool::VIEW_PATH`). A viewer sends its
    /// ticket and nothing more, so it may open no more streams than HTTP/3
    /// needs and has little room to fill.
    #[allow(dead_code, reason = "the edge role (edge.rs) binds it")]
    EdgeViewers,
}

/// How long a QUIC session may take from its first packet to an answered
/// session request, holding a pre-authentication slot: the same as the TLS
/// handshake on the page port.
pub(super) const SESSION_SETUP: Duration = Duration::from_secs(10);

impl WebTransport {
    /// Bind the relay's endpoint on `host:udp_port`. `certs`/`key` is the
    /// operator identity served to native clients; the browser certificate is
    /// generated here.
    pub fn bind(
        config: &ServerConfig,
        certs: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> Result<Self> {
        let bind_addr = config.bind_addr(config.udp_port)?;
        let mut web = Self::bind_with(bind_addr, Some((certs, key)), Role::Relay)?;
        // Only the relay's page offers the tunnel
        Arc::get_mut(&mut web.info)
            .expect("nothing holds the page's info yet")
            .tcp = config.tcp_fallback;
        Ok(web)
    }

    /// Bind on `addr` as `role`. `native` is the operator identity served to
    /// native clients (`NATIVE_SNI`); without one, everyone gets the browser
    /// certificate, which is generated here.
    pub(crate) fn bind_with(
        bind_addr: SocketAddr,
        native: Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>,
        role: Role,
    ) -> Result<Self> {
        // Browsers pin the certificate by hash (serverCertificateHashes), the
        // SANs just keep it honest: the bind IP when it is a concrete one,
        // plus localhost.
        let mut sans = Vec::new();
        if !bind_addr.ip().is_unspecified() {
            sans.push(bind_addr.ip().to_string());
        }
        sans.push("localhost".to_string());

        let (browser, cert_hash) = browser_key(&sans)?;
        let native = native
            .map(|(certs, key)| certified_key(certs, key))
            .transpose()
            .context("invalid TLS certificate/key for the QUIC endpoint")?;
        let picker = Arc::new(CertPicker {
            native,
            browser: RwLock::new(browser),
        });
        let socket =
            udp_socket(bind_addr).with_context(|| format!("failed to bind QUIC on {bind_addr}"))?;
        let endpoint = Endpoint::server(server_config(socket, picker.clone(), role))
            .with_context(|| format!("failed to bind QUIC on {bind_addr}"))?;

        Ok(Self {
            endpoint,
            picker,
            sans,
            hashes: watch::Sender::new(vec![*cert_hash.as_ref()]),
            info: Arc::new(WtInfo {
                port: bind_addr.port(),
                cert_hash: RwLock::new(cert_hash),
                tcp: false,
            }),
            setup_time: SESSION_SETUP,
        })
    }

    pub fn info(&self) -> Arc<WtInfo> {
        self.info.clone()
    }

    /// The SHA-256 of the browser certificate, then of the one it replaced:
    /// what an edge tells its core to send viewers (`EdgeMsg::CertRotated`).
    /// Changes at each rotation.
    #[allow(dead_code, reason = "the edge role (edge.rs) watches it")]
    pub(crate) fn cert_hashes(&self) -> watch::Receiver<Vec<[u8; 32]>> {
        self.hashes.subscribe()
    }

    #[cfg(test)]
    pub(super) fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    /// The relay's accept loop: `serve` with the relay's `Routes`.
    pub async fn run(self, state: Arc<ServerState>, limits: Arc<ConnLimits>) {
        let routes = Arc::new(Routes::relay(&state));
        self.serve(limits, routes).await;
    }

    /// Accept sessions forever, each on the route its path names. Every
    /// connection holds one of `limits`' pre-authentication slots from its
    /// first packet on, and hands it to its route. The browser certificate is
    /// replaced every 7 days (`VOIPC_WT_ROTATE_SECS` overrides the interval
    /// for testing) by the clock on the wall (`renew_due`); running sessions
    /// keep their old one.
    pub(crate) async fn serve(self, limits: Arc<ConnLimits>, routes: Arc<Routes>) {
        let rotate_every = std::env::var("VOIPC_WT_ROTATE_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|secs| *secs > 0)
            .map(Duration::from_secs)
            .unwrap_or(Duration::from_secs(7 * 24 * 60 * 60));
        let mut made = SystemTime::now();
        let hour = Duration::from_secs(60 * 60);
        let mut rotate = tokio::time::interval((rotate_every / 4).min(hour));
        rotate.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        rotate.tick().await; // the first tick fires immediately

        loop {
            let incoming = tokio::select! {
                incoming = self.endpoint.accept() => incoming,
                _ = rotate.tick() => {
                    let now = SystemTime::now();
                    if renew_due(made, now, rotate_every) && self.rotate_certificate() {
                        made = now;
                    }
                    continue;
                }
            };

            let peer = incoming.remote_address();
            // Spoofed Initials must not pin connection slots (a slot is held for
            // the whole 10 s handshake timeout): make an unvalidated source prove
            // it can receive at that address first. Costs one round trip per
            // connect — quinn only skips it with NEW_TOKENs, which need its
            // `bloom` feature, and wtransport does not enable it.
            if !incoming.remote_address_validated() {
                debug!(%peer, "retry: address not validated yet");
                incoming.retry();
                continue;
            }
            if routes
                .accept
                .as_ref()
                .is_some_and(|accept| !accept(peer.ip()))
            {
                limits.count("refused", "banned");
                debug!(%peer, "refusing session: banned");
                incoming.refuse();
                continue;
            }
            let slot = match limits.acquire_slot(peer.ip()) {
                Ok(slot) => slot,
                Err(reason) => {
                    debug!(%peer, "rejecting session: {reason}");
                    incoming.refuse();
                    continue;
                }
            };

            let (limits, routes) = (limits.clone(), routes.clone());
            let setup_time = self.setup_time;
            tokio::spawn(async move {
                // One deadline for the whole setup, the QUIC handshake and then
                // the answer to the session request: a peer that lets the
                // answer stall (no flow-control credit) would otherwise keep
                // its pre-authentication slot as long as it answers pings
                // (S-003). Dropped on expiry, the request closes the connection,
                // also under a stream whose first bytes never came: only our
                // wtransport fork ends the tasks that wait for those (upstream
                // issue #330).
                let setup = async {
                    let request = match incoming.await {
                        Ok(request) => request,
                        Err(e) => return Err(("QUIC handshake failed", e.to_string())),
                    };
                    let Some(route) = routes.find(request.path()).cloned() else {
                        request.not_found().await;
                        return Err(("unknown path", String::new()));
                    };
                    match request.accept().await {
                        Ok(connection) => Ok((connection, route)),
                        Err(e) => Err(("session accept failed", e.to_string())),
                    }
                };
                match tokio::time::timeout(setup_time, setup).await {
                    Ok(Ok((connection, route))) => route(connection, peer, slot).await,
                    Ok(Err((why, detail))) => {
                        limits.count("setup failed", why);
                        debug!(%peer, "rejecting session: {why} {detail}");
                    }
                    Err(_) => {
                        limits.count("setup failed", "session setup timed out");
                        debug!(%peer, "session setup timed out");
                    }
                }
            });
        }
    }

    /// Whether there is a new one.
    pub(super) fn rotate_certificate(&self) -> bool {
        let (key, cert_hash) = match browser_key(&self.sans) {
            Ok(fresh) => fresh,
            Err(e) => {
                warn!("browser certificate rotation failed: {e}");
                return false;
            }
        };
        let hash: [u8; 32] = *cert_hash.as_ref();
        *self
            .picker
            .browser
            .write()
            .unwrap_or_else(PoisonError::into_inner) = key;
        *self
            .info
            .cert_hash
            .write()
            .unwrap_or_else(PoisonError::into_inner) = cert_hash;
        // The new one first, then the one it replaced; an older one goes
        self.hashes.send_modify(|hashes| {
            let previous = hashes.first().copied();
            *hashes = std::iter::once(hash).chain(previous).collect();
        });
        info!("rotated browser certificate");
        true
    }
}

/// A session past its setup, handed to what serves its path: its connection,
/// its peer, and its pre-authentication slot. The route holds the slot for as
/// long as the connection should count in `ConnLimits`' pre pool, and drops it
/// when that ends.
pub(crate) type Route = Arc<
    dyn Fn(Connection, SocketAddr, PreSlot) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// Whether an address may connect at all (`Routes::accept`).
pub(crate) type AcceptFilter = Arc<dyn Fn(IpAddr) -> bool + Send + Sync>;

/// What an endpoint serves (`WebTransport::serve`): who may connect, and the
/// session paths it answers. Any other path is answered 404.
pub(crate) struct Routes {
    /// Asked of every address before anything is spent on it; `false` refuses
    /// the connection, counted as a ban. The relay's is its ban list
    /// (`bans::refused_at_accept`); an edge has none.
    pub accept: Option<AcceptFilter>,
    paths: Vec<(&'static str, Route)>,
}

impl Routes {
    pub(crate) fn new(accept: Option<AcceptFilter>) -> Self {
        Self {
            accept,
            paths: Vec::new(),
        }
    }

    /// Serve sessions opened at `path` with `route`.
    pub(crate) fn at<F, Fut>(mut self, path: &'static str, route: F) -> Self
    where
        F: Fn(Connection, SocketAddr, PreSlot) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let route: Route = Arc::new(
            move |connection: Connection,
                  peer: SocketAddr,
                  slot: PreSlot|
                  -> Pin<Box<dyn Future<Output = ()> + Send>> {
                Box::pin(route(connection, peer, slot))
            },
        );
        self.paths.push((path, route));
        self
    }

    /// The relay's: its ban list at accept, client sessions, and the links of
    /// its media edges while it has any (`pool::serves_edges`; without edges
    /// that path is not found, as any other).
    pub(crate) fn relay(state: &Arc<ServerState>) -> Self {
        let bans = state.clone();
        let sessions = state.clone();
        let routes = Self::new(Some(Arc::new(move |ip| {
            !crate::bans::refused_at_accept(&bans, ip)
        })))
        .at(SESSION_PATH, move |connection, peer, slot| {
            let state = sessions.clone();
            async move {
                // Held for the session's life: signed in, it counts in the
                // main pool instead (`promote`) and comes back here at the end
                let _slot = slot;
                run_session(connection, state, peer).await;
            }
        });
        if !crate::pool::serves_edges(state) {
            return routes;
        }
        let links = state.clone();
        routes.at(POOL_PATH, move |connection, peer, slot| {
            crate::pool::run_link(connection, links.clone(), peer, slot)
        })
    }

    pub(super) fn find(&self, path: &str) -> Option<&Route> {
        self.paths
            .iter()
            .find(|(served, _)| *served == path)
            .map(|(_, route)| route)
    }
}
