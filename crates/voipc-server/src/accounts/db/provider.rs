//! Sign-in with a provider (1.8): the flow table, one flow per browser sign-in, its limits by site
//! and block, and the providers this relay offers.

use super::super::Relay;
use super::super::*;
use dashmap::DashMap;
use l4f_accounts::model::User;
use l4f_accounts::oauth::{Kind, Provider};
use l4f_accounts::service::{Intent, LoginStep, OAuth};
use l4f_accounts::util;
use rand::RngExt;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tracing::warn;
use voipc_crypto::bind::BIND_LEN;
use voipc_protocol::types::ProviderKind;
use voipc_relay_rate::RateLimiter;

/// Where a provider sends the browser back (l4f's own path) and where the
/// page's form goes.
pub const CALLBACK_PREFIX: &str = "/account/oauth/";
pub const CONFIRM_PATH: &str = "/account/oauth/confirm";

/// l4f's sealed flow expires after as long (`FLOW_SECS` in its `social.rs`).
pub(in super::super) const FLOW_LIFE: Duration = Duration::from_secs(600);
/// Open flows, all addresses. Each holds a few hundred bytes. A full table makes
/// room (`Flows::sweep`) and refuses nobody.
pub(in super::super) const MAX_FLOWS: usize = 4096;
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
pub(in super::super) const MAX_LIMITERS: usize = 4096;
pub(in super::super) const PRUNE_SECS: u64 = 30;
/// A person choosing what opens the account, and typing a 52-letter key.
pub(crate) const CHOICE_WAIT: Duration = Duration::from_secs(300);
/// What the app takes for "not yet" (`AuthStep::ProviderPending` says it first).
pub const NOT_YET: &str = "Not finished in the browser yet.";
pub(in super::super) const ENDED: &str = "That sign-in has ended. Start again in the app.";

pub(in super::super) fn kind_of(k: ProviderKind) -> Kind {
    match k {
        ProviderKind::Discord => Kind::Discord,
        ProviderKind::Google => Kind::Google,
        ProviderKind::Facebook => Kind::Facebook,
    }
}

pub(in super::super) fn kind_from(k: Kind) -> ProviderKind {
    match k {
        Kind::Discord => ProviderKind::Discord,
        Kind::Google => ProviderKind::Google,
        Kind::Facebook => ProviderKind::Facebook,
    }
}

/// The application at each provider whose id and secret are in the environment
/// (`VOIPC_OAUTH_DISCORD_ID`, `VOIPC_OAUTH_DISCORD_SECRET`, and so on).
pub(in super::super) fn from_env() -> anyhow::Result<Option<OAuth>> {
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
pub(in super::super) enum Purpose {
    SignIn,
    Account { session_id: u32 },
}

pub(in super::super) enum Outcome {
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

pub(in super::super) enum Stage {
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

pub(in super::super) struct Flow {
    pub(in super::super) kind: Kind,
    /// l4f's sealed flow. It never leaves the relay: the browser is held by the
    /// page's key instead (`Stage::Back`), which needs no cookie of its own.
    pub(in super::super) cookie: String,
    pub(in super::super) state: String,
    pub(in super::super) code: String,
    /// Wrong codes typed on the page so far (`TRIES`).
    pub(in super::super) tries: u8,
    pub(in super::super) purpose: Purpose,
    pub(in super::super) started: Instant,
    pub(in super::super) stage: Stage,
    /// Who started it: an IPv6 /48, or an IPv4 address.
    pub(in super::super) who: IpAddr,
}

/// The flows in progress.
#[derive(Default)]
pub struct Flows {
    pub(in super::super) by_ticket: DashMap<[u8; 32], Flow>,
    pub(in super::super) by_state: DashMap<String, [u8; 32]>,
    /// Flows per address (`ConnLimits` key): each asks a provider nothing yet,
    /// but holds memory for ten minutes.
    pub(in super::super) starts: DashMap<IpAddr, RateLimiter>,
    /// The same per /48 and per /32. Maps of their own: a /48's key is also the /64
    /// key of its subnet 0.
    pub(in super::super) site_starts: DashMap<IpAddr, RateLimiter>,
    pub(in super::super) block_starts: DashMap<IpAddr, RateLimiter>,
    /// When, in seconds, the limiters were last pruned and a full table last logged.
    pub(in super::super) pruned: AtomicU64,
    pub(in super::super) full_said: AtomicU64,
}

impl Flows {
    pub(in super::super) fn remove(&self, ticket: &[u8; 32]) -> Option<Flow> {
        let (_, flow) = self.by_ticket.remove(ticket)?;
        self.by_state.remove(&flow.state);
        Some(flow)
    }

    /// Drops what timed out, and makes room in a full table.
    ///
    /// shortcut: a sign-in nobody came back for leaves its l4f session to l4f's
    /// idle sweep, like one a crash left behind; ended here if that ever matters.
    pub(in super::super) fn sweep(&self) {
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
    pub(in super::super) fn admit(&self, ip: IpAddr) -> bool {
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
    pub(in super::super) fn flow_begin(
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
}

pub mod pairing;

#[cfg(test)]
mod tests;
