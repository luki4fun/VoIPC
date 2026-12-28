//! Client transport: the QUIC (WebTransport) endpoint every client connects
//! to, and the HTTP/2-only static page browsers load first (the embedded
//! `client/dist-web` bundle plus `/wt.json`). The TCP fallback for clients
//! that cannot reach UDP lives in `tunnel.rs` and shares the session setup
//! and the media relay below.
//!
//! One session maps onto the native paths: control bytes go through an
//! in-process duplex into `session::handle_connection`, media packets go
//! straight to `media::handle_packet` and come back through the session's
//! `media_tx` queue. The bridge never parses control messages and reads only
//! the frame header of video fragments; all crypto happens in the client.
//!
//! Certificates: browsers pin the endpoint certificate by hash
//! (`serverCertificateHashes`, which requires a short-lived ECDSA cert), so
//! they get a self-signed one the server rotates itself. Native clients pin
//! the operator's certificate (`cert_path`/`key_path`, trust-on-first-use)
//! and ask for it by sending [`NATIVE_SNI`] as the TLS server name.

use std::borrow::Cow;
use std::convert::Infallible;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use bytes::{BufMut as _, Bytes, BytesMut};
use http_body_util::BodyExt as _;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rust_embed::Embed;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio_rustls::server::TlsStream;
use tracing::{debug, info, warn};
use voipc_crypto::bind::{BIND_LEN, EXPORTER_LABEL};
use voipc_protocol::types::UserId;
use wtransport::config::QuicTransportConfig;
use wtransport::endpoint::endpoint_side::Server;
use wtransport::error::{ConnectionError, SendDatagramError};
use wtransport::tls::Sha256Digest;
use wtransport::{
    Connection, Endpoint, Identity, SendStream, ServerConfig as WtServerConfig, VarInt,
};

use voipc_protocol::pool::POOL_PATH;
use voipc_protocol::types::SessionId;
use voipc_protocol::video::{FrameGrouper, RecordReader};

use crate::accounts::provider;
use crate::config::ServerConfig;
use crate::media;
use crate::session::NoFrame;
use crate::state::ServerState;
use crate::{session, ConnLimits, PreSlot};

mod certs;
mod game_routes;
mod linger;
mod page;
mod pumps;
mod quic;
mod quic_session;
mod transport;
pub(crate) use self::certs::{browser_key, NATIVE_SNI};
use self::certs::{certified_key, renew_due, CertPicker};
use self::game_routes::{game_routes, GAME_ROUTES_PATH};
#[cfg(test)]
use self::game_routes::{resolve, routes_within_bounds, RoutesBody};
#[cfg(test)]
use self::page::files;
use self::page::{owned, plain};
pub(crate) use self::page::{serve_h2, WtInfo};
use self::pumps::pump_media_in;
pub(crate) use self::pumps::{
    pump_camera_streams, pump_media_out, pump_video_streams, DatagramSink, KeyframeHook,
    MAX_FRAME_STREAM_BYTES,
};
use self::quic::{server_config, udp_socket};
pub(crate) use self::quic::{trust, udp_drops};
use self::quic_session::run_session;
#[cfg(test)]
use self::quic_session::LINGER;
pub(crate) use self::quic_session::{
    handler_gone, quic_binding, start_session, tls_binding, SessionStart,
};
pub(crate) use self::quic_session::{read_frame, CAMERA_QUEUE};
#[cfg(test)]
use self::transport::SESSION_PATH;
pub(crate) use self::transport::{Role, Routes, WebTransport};

//
// A game server telling the relay who may hear whom, for a channel whose
// `routed` flag is on. Everything about the shape of this is chosen so the
// relay learns as little as it can while still being able to enforce:
//
// - **Buses are opaque.** The game server hashes and salts its own names
//   (per run — that is what `boot` is for) before sending them. We hash them
//   again to a `u64`, resolve them to "who hears whom" here, and forget them.
//   There is no map from a bus id to anything, and an id means nothing between
//   one run and the next.
// - **No coordinates.** `deny_unknown_fields` means a well-meaning mod cannot
//   even send one by accident — the POST is refused rather than silently
//   carrying a position into a log.
// - **No reading back.** There is deliberately no `GET /sessions`: it would
//   walk straight past the pseudonyms an anonymous channel hands out and the
//   member list `hide_members` hides. A game token is not an admin token.

#[cfg(test)]
mod tests;
