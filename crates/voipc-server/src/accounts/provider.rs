//! Sign-in with a provider (Discord, Google, Facebook), on a relay with a web
//! address (`[accounts] public_url`) and an application at each provider.
//!
//! The relay is the OAuth client; an app only opens a browser. `AccountStart::
//! Provider` makes a flow and answers with the page and a ticket, and the
//! connection ends: an app the system suspends while the browser is open loses
//! nothing. The provider sends the browser back here, the person taps the code
//! their app shows, and only then is the provider asked who it is. The app comes
//! back with the ticket (`AccountStart::ProviderResume`).
//!
//! **A provider vouches for the person, never for the vault.** The relay sees all
//! a provider says, so nothing of it may open anything, and that is what the rest
//! of this file holds to:
//! - The vault goes out without `slot.pass`, which would allow guessing the
//!   password offline. What opens it is the recovery key, another device, or a
//!   sign-in with the password instead.
//! - Nobody gets in without the identity's signature over a challenge, or claiming
//!   an account nobody has opened. A hijacked provider account alone joins no
//!   channel and takes no live session over.
//! - This path never replaces an identity, whatever the session's freshness says:
//!   a code passing makes it fresh, and the code proves nothing about the vault.
//!
//! The code on the page is against somebody sending a person their own link. Only
//! the browser the provider sent back holds the page's key, so they cannot tap for
//! that person. It is not perfect (they can say which code to tap, or ask for that
//! page's address), which is why a person who got this far has still opened nothing.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;
use voipc_crypto::bind::BIND_LEN;

use bytes::{Bytes, BytesMut};
use http_body_util::Full;
use hyper::header::{self, HeaderValue};
use hyper::{Response, StatusCode};
use l4f_accounts::model::{AccountId, SessionInfo, User};
use l4f_accounts::oauth::Kind;
use l4f_accounts::service::{Host, Intent, LoginStep, NewSession, SocialOutcome};
use l4f_accounts::store::Store;
use l4f_accounts::{pow, util};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tracing::{info, warn};
use voipc_protocol::messages::{
    AccountReply, AuthContinue, AuthStep, ServerMessage, PAIR_NOBODY_ONLINE, PAIR_NO_ANSWER,
    PAIR_SAID_NO, PAIR_TOO_LATE, PAIR_TOO_MANY,
};
use voipc_protocol::types::{LinkedProvider, PowChallenge, ProviderKind, VaultBlob};

use super::links;
use super::{
    next, refused, second_factor, step, unexpected, vault_item_ok, Relay, SignedIn, BUSY, GK_NS,
    PINS_NS, RESET_KEY_LEN, SLOT_RESET, STEP_WAIT, VAULT_MAX_ITEMS, VAULT_NS, VAULT_TOTAL_BYTES,
};
use crate::state::ServerState;

// The tables, by one glob while the parts below still reach them as `super::` (d8 splits them)
use super::db::provider::*;

pub(crate) mod back;
pub(crate) mod linked;
pub(crate) mod page;
pub(crate) mod pairing;

/// `AccountStart::Provider`.
pub(super) async fn provider_open<S: AsyncWrite + Unpin>(
    relay: &Relay,
    stream: &mut S,
    kind: ProviderKind,
    ip: IpAddr,
    binding: Option<[u8; BIND_LEN]>,
) -> Result<(), String> {
    let (url, code, ticket) =
        relay.flow_begin(kind, Purpose::SignIn, Intent::Login, None, ip, binding)?;
    step(
        stream,
        AuthStep::OpenBrowser {
            url,
            code,
            ticket: ticket.to_vec(),
        },
    )
    .await
}
