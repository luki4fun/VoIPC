//! The encrypted file cache (protocol v13, `[files]`).
//!
//! A file posted in chat is sealed by its sender's client
//! (`voipc_crypto::file`), so what the relay holds is a blob it has no key for,
//! under the blob's id: its SHA-256. The control stream only negotiates
//! (`FileUpload`, `FileFetch`); the bytes go over HTTPS on the TLS port,
//! `PUT`/`GET /f/v1/<hash>`, in chunks of at most 1 MiB, with a ticket the
//! control stream handed out. Never over the QUIC connection: its stream
//! readers take one stream at a time and its flow control is shared, so a file
//! there would stall video and chat behind it.
//!
//! - **Who may.** A blob is registered under the conversations it was posted
//!   in, and is handed only to a member of one of them: a channel's current
//!   members, a direct conversation's two parties (by account, else by the
//!   guest's connection; a kept one's account must exist). Whoever holds a
//!   hash, which only its messages carry, may post it again (a forward) and
//!   so fetch it: the check keeps out who never had the message, and the key
//!   was never the relay's to keep. Anyone else is refused before the store
//!   is asked (`resolve`).
//! - **How long.** A fetch keeps a blob for `cache_mins` more, but never past
//!   `max_age_hours` after it arrived. All blobs together stay under
//!   `max_total_mb`: the least recently used goes first. Nothing survives a
//!   restart; blob files are wiped at start.
//! - **When it has gone.** Its registration stays (`REGISTRATION_LIFETIME`).
//!   A fetch then asks the other members online of the asker's conversation,
//!   and of no other (`FileWanted`, which names nobody); a client that holds
//!   the blob and a message referring to it uploads it again, and whoever
//!   waited is served. A member's fetch of a hash not registered in their
//!   conversation (posted before a restart, long ago, or never) asks it the
//!   same way: unknown and elsewhere look alike, and a blob stored for other
//!   conversations waits until a member of theirs posts it there. Each
//!   conversation is asked at most once per `SEEK_TIMEOUT` for a hash. If
//!   nobody starts within `SEEK_TIMEOUT` of a waiter's fetch:
//!   `FileUnavailable`.
//! - **Uploads.** One per blob at a time, one chunk at a time, each checked
//!   before its body is read; another member with the same blob waits, and
//!   hears `FileStored` when it lands. One that stalls passes on
//!   (`UPLOAD_IDLE`; `QUEUED_IDLE` with somebody queued, `FIRST_BYTE` before
//!   its first chunk), and a seek asks with an upload under way too, since
//!   whoever uploads need not hold the blob. A blob is visible only once its
//!   bytes, each chunk on disk before it counts, hash to its id. Its
//!   reservation evicts nothing: cached blobs go for bytes as they arrive.
//! - **Budgets.** Bytes per hour each way, per connection and per address
//!   (`limit_key`), charged when a ticket is handed out; and the control
//!   messages themselves, so a flood of uploads that never finish cannot
//!   crowd out the index.
//! - **Tickets.** 128 random bits, bound to the session, the blob and the
//!   direction; ten minutes, or until the session ends (an upload's slides
//!   with each chunk of `SLIDE_CHUNK` or more, up to `UPLOAD_MAX_LIFE`); compared in constant
//!   time. One that matches nothing counts against the address (`GUESSES`);
//!   one that was good a moment ago hears "gone" and counts for nothing.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tracing::debug;
#[cfg(test)]
use voipc_protocol::conv::hex;
use voipc_protocol::conv::unhex;
use voipc_protocol::messages::ServerMessage;
use voipc_protocol::types::{ChannelId, FileConv, SessionId, UserId};

#[cfg(test)]
use crate::config::FilesConfig;
use crate::state::{ServerState, UserSession};
use voipc_relay_control::send_msg;
use voipc_relay_control::ControlTx;

mod serve;
mod session;
#[cfg(test)]
pub(crate) use self::serve::http;
pub(crate) use self::serve::{
    finish_get, finish_put, is_file_path, prepare, serve_http1, text, Prepared, Reply,
};
#[cfg(test)]
use self::serve::{read_body, BODY_IDLE, BODY_TIME};
pub(crate) use self::session::{
    channel_gone, deliver, handle_cancel, handle_fetch, handle_upload, left_channel, session_ended,
    sweep,
};
#[cfg(test)]
use self::session::{conv_for, resolve, sessions_of};
pub(crate) use voipc_relay_files::Out;
pub(crate) use voipc_relay_files::{
    direct, wipe, Claim, FileStore, Get, Party, Place, Put, MAX_CHUNK, SWEEP_EVERY,
};
use voipc_relay_files::{Why, NOT_HERE, NO_FILES};
#[cfg(test)]
use voipc_relay_files::{GUESSES, MAX_TICKETS};

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::config::ServerConfig;
    use crate::settings::ServerSettings;

    pub(crate) use voipc_relay_files::test_support::{config_in, TempDir};

    /// A server state with a file cache in a fresh directory.
    pub(crate) fn state_with_files(
        tweak: impl FnOnce(&mut FilesConfig),
    ) -> (Arc<ServerState>, TempDir) {
        let dir = TempDir::new();
        let mut files = config_in(&dir);
        tweak(&mut files);
        let mut state = ServerState::new(
            &ServerConfig::default(),
            ServerSettings::default(),
            Vec::new(),
            "test-admin-token".into(),
        );
        state.files = Some(Arc::new(FileStore::open(&files).unwrap()));
        (Arc::new(state), dir)
    }

    pub(crate) use voipc_relay_files::test_support::blob;

    pub(crate) fn path_of(hash: &[u8; 32]) -> String {
        format!("/f/v1/{}", hex(hash))
    }

    /// An upload ticket for `size` bytes of `hash`, as if session 1 had asked.
    pub(crate) fn upload_ticket(state: &ServerState, hash: [u8; 32], size: u64) -> String {
        let store = state.files.as_ref().unwrap();
        let out = store.upload(hash, Place::Channel(1), size, (1, IP), Instant::now());
        out.into_iter()
            .find_map(|o| match o {
                Out::To(_, ServerMessage::FileUploadReady { ticket, .. }) => Some(ticket),
                _ => None,
            })
            .expect("an upload ticket")
    }

    /// A download ticket for `hash`, as if session 2 had asked.
    pub(crate) fn read_ticket(state: &ServerState, hash: [u8; 32]) -> String {
        let store = state.files.as_ref().unwrap();
        let out = store.fetch(hash, Place::Channel(1), (2, IP), Instant::now());
        out.into_iter()
            .find_map(|o| match o {
                Out::To(_, ServerMessage::FileReady { ticket, .. }) => Some(ticket),
                _ => None,
            })
            .expect("a download ticket")
    }

    const IP: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
}

#[cfg(test)]
mod tests;
