//! The QUIC endpoint's configuration: receive windows, UDP buffers, viewer stream limits,
//! and connection ids.

use super::*;

/// Most a signed-in peer (or an edge that proved itself) may have in flight towards us per
/// connection, across every stream (see `server_config`).
const RECEIVE_WINDOW: u32 = 2 * 1024 * 1024;

/// The same for a stranger, until `trust`: two of the largest sign-in frames. A stranger sends
/// one at a time and gets it read; what it sends beside them nobody reads.
pub(super) const FIRST_RECEIVE_WINDOW: u32 = 128 * 1024;

/// This peer signed in: room for a sharer's video.
pub(crate) fn trust(connection: &Connection) {
    connection
        .quic_connection()
        .set_receive_window(RECEIVE_WINDOW.into());
}

/// What the kernel may hold for the relay's one UDP socket, each way. Every client's QUIC
/// packets wait here while the endpoint is busy, and what does not fit is dropped without a
/// word. At Linux's usual 212 KiB, one soak of 2000 clients dropped 340,000 packets, and
/// clients lost their handshakes to it. Linux caps this at `net.core.rmem_max` and
/// `wmem_max`, so a relay on the usual limit gets about twice the old size and says so.
/// Asked big for a relay of tens of thousands; told about only below `UDP_BUFFER_ENOUGH`,
/// which carries a few thousand (5000 idle clients connecting dropped 1621 at 8 MiB).
pub(super) const UDP_BUFFER: usize = 64 * 1024 * 1024;

pub(super) const UDP_BUFFER_ENOUGH: usize = 8 * 1024 * 1024;

/// Datagrams the kernel dropped on the relay's UDP socket because its buffer was full
/// (`drops`, the last column of the kernel's udp and udp6 tables, for sockets bound to `port`).
/// The relay logs nothing about them otherwise. `None` where neither table can be read, said
/// once in the log on Linux.
pub fn udp_drops(port: u16) -> Option<u64> {
    let mut found = None;
    // Not /proc/net: a unit with ProcSubset=pid, as OPERATING.md 3 has it, hides that link
    for table in ["/proc/self/net/udp", "/proc/self/net/udp6"] {
        let Ok(text) = std::fs::read_to_string(table) else {
            continue;
        };
        let sum = found.get_or_insert(0);
        for row in text.lines().skip(1) {
            let cols: Vec<&str> = row.split_whitespace().collect();
            let bound = cols
                .get(1)
                .and_then(|a| a.rsplit(':').next())
                .and_then(|p| u16::from_str_radix(p, 16).ok());
            if bound == Some(port) {
                let drops: u64 = cols.last().and_then(|d| d.parse().ok()).unwrap_or(0);
                *sum += drops;
            }
        }
    }
    static SAID: std::sync::Once = std::sync::Once::new();
    if found.is_none() && cfg!(target_os = "linux") {
        SAID.call_once(|| {
            warn!("the kernel's count of dropped UDP datagrams cannot be read (/proc/self/net/udp): the log and the Load tab show none")
        });
    }
    found
}

pub(super) fn udp_socket(addr: SocketAddr) -> std::io::Result<std::net::UdpSocket> {
    let socket = socket2::Socket::new(
        socket2::Domain::for_address(addr),
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    if addr.is_ipv6() {
        socket.set_only_v6(false)?;
    }
    socket.bind(&addr.into())?;
    // Not fatal: a smaller buffer is what every relay had before
    let _ = socket.set_recv_buffer_size(UDP_BUFFER);
    let _ = socket.set_send_buffer_size(UDP_BUFFER);
    let got = socket.recv_buffer_size()?.min(socket.send_buffer_size()?);
    if got < UDP_BUFFER_ENOUGH {
        warn!(
            bytes = got,
            "small UDP buffers: a busy relay drops packets. \
             Set net.core.rmem_max and net.core.wmem_max to 4194304 (OPERATING.md)"
        );
    }
    Ok(socket.into())
}

/// An edge's viewer (`Role::EdgeViewers`) may open HTTP/3's three streams
/// (control and the two QPACK ones) and one more; its ticket goes on a
/// bidirectional stream.
pub(super) const VIEWER_UNI_STREAMS: u32 = 4;

/// What a viewer may have in flight to an edge, across every stream: HTTP/3's
/// settings, the session request and a ticket are a few hundred bytes.
pub(super) const VIEWER_RECEIVE_WINDOW: u32 = 64 * 1024;

/// Datagrams a viewer sends an edge are never read, so quinn would hold the
/// last of them for the connection's life: this little.
pub(super) const VIEWER_DATAGRAMS: usize = 16 * 1024;

pub(super) fn server_config(
    socket: std::net::UdpSocket,
    picker: Arc<CertPicker>,
    role: Role,
) -> WtServerConfig {
    let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])
    .expect("ring supports TLS 1.3")
    .with_no_client_auth()
    .with_cert_resolver(picker);
    tls.alpn_protocols = vec![b"h3".to_vec()];

    // Every video frame is one unidirectional stream, so the stream limit is
    // the number of frames in flight per direction. quinn's defaults (100
    // streams, a 10 MB send window) let a slow link buffer seconds of video
    // inside QUIC before anything upstream noticed. 24 is 60 fps over a
    // 300 ms round trip plus a browser's three HTTP/3 streams. The window
    // bounds browser viewers, whose own stream limit we cannot set. FIFO
    // because every viewer reads frame streams one after another: round-robin
    // across 24 of them only delays each frame's last byte under congestion.
    // bernd: a byte window is a time window only at a given bitrate. 512 KiB
    // per 300 ms round trip caps a viewer at about 14 Mbit/s, twice the
    // highest share (1080p at 60 fps, 7.5 Mbit/s), and the largest keyframe
    // (255 fragments, about 320 KB) still fits in one window. A faster share
    // or a longer round trip needs a larger window.
    //
    // What a peer may make us *hold* is bounded here too. quinn buffers every
    // byte sent on a stream the moment it arrives, accepted by us or not, up
    // to each stream's window, and by default nothing caps the sum: 100 bidi
    // and 24 uni streams at 1.25 MB each let a client that never logs in park
    // ~155 MB here per connection, 32 connections per address. The
    // connection-wide window caps all of it, whatever the stream count: a small
    // one until sign-in (`FIRST_RECEIVE_WINDOW`), then `RECEIVE_WINDOW`. 2 MiB
    // per 300 ms round trip is ~56 Mbit/s of sharer uplink, several times the
    // highest share. Datagrams are drained as they come; 256 KiB is half a
    // minute of voice.
    let mut transport = QuicTransportConfig::default();
    transport
        .max_concurrent_uni_streams(24u32.into())
        .receive_window(FIRST_RECEIVE_WINDOW.into())
        .datagram_receive_buffer_size(Some(256 * 1024))
        // Voice that cannot go out within about a second is stale: quinn
        // drops the oldest instead of bursting seconds of it after a stall
        // (its default holds 1 MiB). Not smaller, as the talker's is
        // (client transport.rs): this endpoint also feeds media edges, and a
        // core's link to an edge carries the audio of up to 64 shares (at
        // 64 KiB, about 80 ms of it), which must not drop on an ordinary
        // congested moment. A listener's stalled downlink is bounded at the
        // listener: its jitter buffer plays only the newest frames of a burst.
        .datagram_send_buffer_size(64 * 1024)
        .send_window(512 * 1024)
        .send_fairness(false);
    if let Role::EdgeViewers = role {
        transport
            .max_concurrent_uni_streams(VIEWER_UNI_STREAMS.into())
            .receive_window(VIEWER_RECEIVE_WINDOW.into())
            .datagram_receive_buffer_size(Some(VIEWER_DATAGRAMS));
    }

    let mut config = WtServerConfig::builder()
        .with_bind_socket(socket)
        .with_custom_tls_and_transport(tls, transport)
        // An idle client must not hit its own idle timeout; a vanished peer
        // still trips ours (30 s default) because it never acks.
        .keep_alive_interval(Some(Duration::from_secs(10)))
        .build();
    config
        .quic_endpoint_config_mut()
        .cid_generator(|| Box::new(RandomCids));
    config
}

/// Connection ids of 8 random bytes. quinn's default draws 3 random bytes of 8 and does not
/// check a Retry's id against the up to 8 a live connection holds: at 2000 online about one
/// connect in 2000 drew a live id, its client's next Initial went to that other connection,
/// and it timed out with nothing in our log. At 100k online that is one connect in 20.
pub(super) struct RandomCids;

impl wtransport::quinn::ConnectionIdGenerator for RandomCids {
    fn generate_cid(&mut self) -> wtransport::quinn::ConnectionId {
        wtransport::quinn::ConnectionId::new(&rand::random::<[u8; 8]>())
    }

    fn cid_len(&self) -> usize {
        8
    }

    fn cid_lifetime(&self) -> Option<Duration> {
        None
    }
}
