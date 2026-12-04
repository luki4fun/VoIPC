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

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use voipc_crypto::bind::BIND_LEN;

use bytes::{Bytes, BytesMut};
use dashmap::DashMap;
use http_body_util::Full;
use hyper::header::{self, HeaderValue};
use hyper::{Response, StatusCode};
use l4f_accounts::model::{AccountId, SessionInfo, User};
use l4f_accounts::oauth::{Kind, Provider};
use l4f_accounts::service::{Host, Intent, LoginStep, NewSession, OAuth, SocialOutcome};
use l4f_accounts::store::Store;
use l4f_accounts::{pow, util};
use rand::RngExt;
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
use voipc_relay_rate::RateLimiter;

pub(crate) mod back;
pub(crate) mod linked;
pub(crate) mod page;
pub(crate) mod pairing;

/// Where a provider sends the browser back (l4f's own path) and where the
/// page's form goes.
pub const CALLBACK_PREFIX: &str = "/account/oauth/";
pub const CONFIRM_PATH: &str = "/account/oauth/confirm";

/// l4f's sealed flow expires after as long (`FLOW_SECS` in its `social.rs`).
const FLOW_LIFE: Duration = Duration::from_secs(600);
/// Open flows, all addresses. Each holds a few hundred bytes. A full table makes
/// room (`Flows::sweep`) and refuses nobody.
const MAX_FLOWS: usize = 4096;
/// Flows started per IPv6 /48, which holds 65 536 of the /64s `starts` counts:
/// enough for a carrier's pool on a move day, a small share of `MAX_FLOWS`. Four
/// /64s at full pace use it up, which costs only others on that /48.
const SITE_BURST: f64 = 64.0;
const SITE_REFILL: f64 = 1.0 / 10.0;
/// The same per IPv6 /32, which holds 65 536 /48s and can be leased by one stranger.
const BLOCK_BURST: f64 = 256.0;
const BLOCK_REFILL: f64 = 1.0;
/// Past this many limiters in a map, those whose budget is whole again go, at most
/// once in `PRUNE_SECS`.
const MAX_LIMITERS: usize = 4096;
const PRUNE_SECS: u64 = 30;
/// A person choosing what opens the account, and typing a 52-letter key.
pub(crate) const CHOICE_WAIT: Duration = Duration::from_secs(300);
/// What the app takes for "not yet" (`AuthStep::ProviderPending` says it first).
pub const NOT_YET: &str = "Not finished in the browser yet.";
const ENDED: &str = "That sign-in has ended. Start again in the app.";

fn kind_of(k: ProviderKind) -> Kind {
    match k {
        ProviderKind::Discord => Kind::Discord,
        ProviderKind::Google => Kind::Google,
        ProviderKind::Facebook => Kind::Facebook,
    }
}

fn kind_from(k: Kind) -> ProviderKind {
    match k {
        Kind::Discord => ProviderKind::Discord,
        Kind::Google => ProviderKind::Google,
        Kind::Facebook => ProviderKind::Facebook,
    }
}

/// The application at each provider whose id and secret are in the environment
/// (`VOIPC_OAUTH_DISCORD_ID`, `VOIPC_OAUTH_DISCORD_SECRET`, and so on).
pub(super) fn from_env() -> anyhow::Result<Option<OAuth>> {
    let mut providers: Vec<Provider> = [
        (Kind::Discord, "DISCORD"),
        (Kind::Google, "GOOGLE"),
        (Kind::Facebook, "FACEBOOK"),
    ]
    .into_iter()
    .filter_map(|(kind, env)| {
        let id = std::env::var(format!("VOIPC_OAUTH_{env}_ID")).ok()?;
        let secret = std::env::var(format!("VOIPC_OAUTH_{env}_SECRET")).ok()?;
        Some(Provider::new(kind, id, secret))
    })
    .collect();
    if providers.is_empty() {
        return Ok(None);
    }
    // A stand-in provider for test-provider.mjs, compiled into test builds only:
    // no release is built with VOIPC_SELFTEST. The page stays the provider's own.
    if option_env!("VOIPC_SELFTEST").is_some() {
        if let Ok(base) = std::env::var("VOIPC_OAUTH_TEST_BASE") {
            for p in &mut providers {
                p.token_url = format!("{base}/token");
                p.profile_url = format!("{base}/profile");
            }
            let http = reqwest::Client::builder().no_proxy().build()?;
            return Ok(Some(OAuth::new(http, providers)));
        }
    }
    Ok(Some(OAuth::new(
        l4f_accounts::oauth::client(None)?,
        providers,
    )))
}

/// What a flow is for: a sign-in, or a signed-in connection linking a provider
/// or proving itself with one.
#[derive(Clone, Copy)]
enum Purpose {
    SignIn,
    Account { session_id: u32 },
}

enum Outcome {
    Signed(LoginStep),
    Signup {
        cookie: String,
    },
    /// Sign-up is closed: only with an invite (`resume`).
    NoAccount {
        cookie: String,
    },
    Failed(String),
}

enum Stage {
    /// The browser is at the provider.
    Open,
    /// The provider sent it back with this; waiting for the person to type the app's code.
    /// The key is in the page and goes with this code: whoever brought the code has it.
    Back {
        provider_code: String,
        page_key: String,
    },
    /// The code typed; the provider is being asked. A second try ends here.
    Asking,
    Done(Outcome),
}

struct Flow {
    kind: Kind,
    /// l4f's sealed flow. It never leaves the relay: the browser is held by the
    /// page's key instead (`Stage::Back`), which needs no cookie of its own.
    cookie: String,
    state: String,
    code: String,
    /// Wrong codes typed on the page so far (`TRIES`).
    tries: u8,
    purpose: Purpose,
    started: Instant,
    stage: Stage,
    /// Who started it: an IPv6 /48, or an IPv4 address.
    who: IpAddr,
}

/// The flows in progress.
#[derive(Default)]
pub struct Flows {
    by_ticket: DashMap<[u8; 32], Flow>,
    by_state: DashMap<String, [u8; 32]>,
    /// Flows per address (`ConnLimits` key): each asks a provider nothing yet,
    /// but holds memory for ten minutes.
    starts: DashMap<IpAddr, RateLimiter>,
    /// The same per /48 and per /32. Maps of their own: a /48's key is also the /64
    /// key of its subnet 0.
    site_starts: DashMap<IpAddr, RateLimiter>,
    block_starts: DashMap<IpAddr, RateLimiter>,
    /// When, in seconds, the limiters were last pruned and a full table last logged.
    pruned: AtomicU64,
    full_said: AtomicU64,
}

impl Flows {
    fn remove(&self, ticket: &[u8; 32]) -> Option<Flow> {
        let (_, flow) = self.by_ticket.remove(ticket)?;
        self.by_state.remove(&flow.state);
        Some(flow)
    }

    /// Drops what timed out, and makes room in a full table.
    ///
    /// shortcut: a sign-in nobody came back for leaves its l4f session to l4f's
    /// idle sweep, like one a crash left behind; ended here if that ever matters.
    fn sweep(&self) {
        let stale: Vec<[u8; 32]> = self
            .by_ticket
            .iter()
            .filter(|f| f.started.elapsed() > FLOW_LIFE)
            .map(|f| *f.key())
            .collect();
        for ticket in stale {
            self.remove(&ticket);
        }
        if self.by_ticket.len() >= MAX_FLOWS {
            let now = util::now_secs();
            if now >= self.full_said.load(Ordering::Relaxed) + 60 {
                self.full_said.store(now, Ordering::Relaxed);
                warn!("{MAX_FLOWS} provider sign-ins open at once: dropping from whoever holds the most");
            }
        }
        // Full: the oldest of whoever holds the most goes, whatever its stage. Sparing
        // those not back yet would spare nothing an attacker wants, since one request
        // makes any flow of theirs "back". Plain age would leave everyone about a minute
        // against a flood from 2000 addresses; this leaves a person's one flow alone.
        while self.by_ticket.len() >= MAX_FLOWS {
            let mut held = HashMap::<IpAddr, usize>::new();
            for f in self.by_ticket.iter() {
                *held.entry(f.who).or_default() += 1;
            }
            let most = held.values().max().copied();
            let oldest = self
                .by_ticket
                .iter()
                .filter(|f| held.get(&f.who).copied() == most)
                .min_by_key(|f| f.started)
                .map(|f| *f.key());
            let Some(ticket) = oldest else {
                break;
            };
            self.remove(&ticket);
        }
    }

    /// Whether `ip` may start a flow. Its /64 or IPv4 address has a budget, and its
    /// IPv6 /48 and /32 have one too. IPv4 has no shared one (`site_key`): a carrier's
    /// NAT or a community at an event is not one stranger.
    fn admit(&self, ip: IpAddr) -> bool {
        self.prune_limiters();
        // Widest first, so a refused prefix grows the maps under it no further. Only
        // looks: someone over their own limit must not spend their neighbours' budget.
        let mut block = voipc_relay_rate::block_key(ip).map(|key| {
            self.block_starts
                .entry(key)
                .or_insert_with(|| RateLimiter::new(BLOCK_BURST, BLOCK_REFILL))
        });
        if block.as_mut().is_some_and(|b| !b.has_token()) {
            return false;
        }
        let mut site = voipc_relay_rate::site_key(ip).map(|key| {
            self.site_starts
                .entry(key)
                .or_insert_with(|| RateLimiter::new(SITE_BURST, SITE_REFILL))
        });
        if site.as_mut().is_some_and(|b| !b.has_token()) {
            return false;
        }
        let allowed = self
            .starts
            .entry(voipc_relay_rate::limit_key(ip))
            .or_insert_with(|| RateLimiter::new(10.0, 1.0 / 30.0))
            .try_consume();
        if allowed {
            if let Some(b) = block.as_mut() {
                b.try_consume();
            }
            if let Some(b) = site.as_mut() {
                b.try_consume();
            }
        }
        allowed
    }

    /// Like `token_guess_failed`: a budget that is whole again says nothing a new
    /// entry would not. Timed like `take_connect_token`: each walk locks every shard on
    /// the workers voice runs on, and frees nothing while budgets are still refilling.
    fn prune_limiters(&self) {
        let maps = [&self.starts, &self.site_starts, &self.block_starts];
        if maps.iter().all(|m| m.len() <= MAX_LIMITERS) {
            return;
        }
        let now = util::now_secs();
        if now < self.pruned.load(Ordering::Relaxed) + PRUNE_SECS {
            return;
        }
        self.pruned.store(now, Ordering::Relaxed);
        for map in maps {
            map.retain(|_, b| !b.is_full());
        }
    }
}

fn six_digits() -> String {
    format!("{:06}", rand::rng().random_range(0..1_000_000))
}

/// The code the person types on the page. With the connection's exporter it is
/// `voipc_crypto::bind::provider_code` over the provider's address, which an app at 22
/// derives from its own end and shows: through a server that passes the sign-in on, the two
/// differ (W1-24). The app derives it only from l4f's own form of the address
/// (`provider_page_exact`), so such a server cannot change the address until they agree; it
/// could start flows here until two codes agree, which the limits above hold back. Without a
/// binding (it never lacks one), a random code.
fn code_for(binding: Option<[u8; BIND_LEN]>, url: &str) -> String {
    match binding {
        Some(x) => voipc_crypto::bind::provider_code(&x, url.as_bytes()),
        None => six_digits(),
    }
}

impl Relay {
    /// The providers people can sign in with here, or none without a web address.
    pub fn provider_kinds(&self) -> Vec<ProviderKind> {
        self.accounts
            .oauth_kinds()
            .into_iter()
            .map(kind_from)
            .collect()
    }

    /// A new flow: where to send the browser, the code to show, and the ticket.
    fn flow_begin(
        &self,
        kind: ProviderKind,
        purpose: Purpose,
        intent: Intent,
        user: Option<&User>,
        ip: IpAddr,
        binding: Option<[u8; BIND_LEN]>,
    ) -> Result<(String, String, [u8; 32]), String> {
        if !self.providers.admit(ip) {
            return Err("Too many sign-ins from your address. Try again later.".into());
        }
        self.providers.sweep();
        let kind = kind_of(kind);
        let (url, cookie) = self
            .accounts
            .oauth_begin(kind, intent, user, "")
            .map_err(|e| e.message().to_string())?;
        let state = url
            .split(['?', '&'])
            .find_map(|p| p.strip_prefix("state="))
            .ok_or("unexpected sign-in step")?
            .to_string();
        let code = code_for(binding, &url);
        let ticket: [u8; 32] = rand::random();
        self.providers.by_state.insert(state.clone(), ticket);
        self.providers.by_ticket.insert(
            ticket,
            Flow {
                kind,
                cookie,
                state,
                code: code.clone(),
                tries: 0,
                purpose,
                started: Instant::now(),
                stage: Stage::Open,
                who: voipc_relay_rate::site_key(ip)
                    .unwrap_or_else(|| voipc_relay_rate::limit_key(ip)),
            },
        );
        Ok((url, code, ticket))
    }

    /// `AccountStart::Provider`.
    pub(super) async fn provider_open<S: AsyncWrite + Unpin>(
        &self,
        stream: &mut S,
        kind: ProviderKind,
        ip: IpAddr,
        binding: Option<[u8; BIND_LEN]>,
    ) -> Result<(), String> {
        let (url, code, ticket) =
            self.flow_begin(kind, Purpose::SignIn, Intent::Login, None, ip, binding)?;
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
}

#[cfg(test)]
mod tests;
