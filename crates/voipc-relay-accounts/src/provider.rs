//! Sign-in with a provider (1.8): the flow table, one flow per browser sign-in and the steps it
//! goes through, its limits by site and block, and the providers this relay offers.

use super::Relay;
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
pub const FLOW_LIFE: Duration = Duration::from_secs(600);
/// Open flows, all addresses. Each holds a few hundred bytes. A full table makes
/// room (`Flows::sweep`) and refuses nobody.
pub const MAX_FLOWS: usize = 4096;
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
pub const MAX_LIMITERS: usize = 4096;
pub const PRUNE_SECS: u64 = 30;
/// A person choosing what opens the account, and typing a 52-letter key.
pub const CHOICE_WAIT: Duration = Duration::from_secs(300);
/// What the app takes for "not yet" (`AuthStep::ProviderPending` says it first).
pub const NOT_YET: &str = "Not finished in the browser yet.";
pub const ENDED: &str = "That sign-in has ended. Start again in the app.";
/// Wrong codes the page takes before it stops the sign-in. Typed, a slip is likelier than a
/// tap's; a guess still lands three times in a million.
pub const TRIES: u8 = 3;

pub fn kind_of(k: ProviderKind) -> Kind {
    match k {
        ProviderKind::Discord => Kind::Discord,
        ProviderKind::Google => Kind::Google,
        ProviderKind::Facebook => Kind::Facebook,
    }
}

pub fn kind_from(k: Kind) -> ProviderKind {
    match k {
        Kind::Discord => ProviderKind::Discord,
        Kind::Google => ProviderKind::Google,
        Kind::Facebook => ProviderKind::Facebook,
    }
}

/// The application at each provider whose id and secret are in the environment
/// (`VOIPC_OAUTH_DISCORD_ID`, `VOIPC_OAUTH_DISCORD_SECRET`, and so on).
pub fn from_env() -> anyhow::Result<Option<OAuth>> {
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
pub enum Purpose {
    SignIn,
    Account { session_id: u32 },
}

pub enum Outcome {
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

pub enum Stage {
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

pub struct Flow {
    pub kind: Kind,
    /// l4f's sealed flow. It never leaves the relay: the browser is held by the
    /// page's key instead (`Stage::Back`), which needs no cookie of its own.
    pub cookie: String,
    pub state: String,
    pub code: String,
    /// Wrong codes typed on the page so far (`TRIES`).
    pub tries: u8,
    pub purpose: Purpose,
    pub started: Instant,
    pub stage: Stage,
    /// Who started it: an IPv6 /48, or an IPv4 address.
    pub who: IpAddr,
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

/// Where a flow is, for the app asking after it (`Flows::progress`).
pub struct Progress {
    /// Younger than `FLOW_LIFE`.
    pub live: bool,
    /// The browser is through with it (`Stage::Done`).
    pub done: bool,
}

/// What the provider sending the browser back did to its flow (`Flows::back`).
pub enum Returned {
    /// Back with the provider's code: the page asks for the app's, and holds this key.
    AskCode { state: String, page_key: String },
    /// Said no at the provider.
    Cancelled,
    /// No such flow, another provider's, too old, or at a step this does not follow.
    Ended,
}

/// What the page's form did to its flow (`Flows::typed`).
pub enum Typed {
    /// No such flow, not back from the provider, or not the page's key.
    Ended,
    /// Cancelled on the page.
    Cancelled,
    /// Not the app's code; `left` tries remain.
    Wrong { state: String, left: u8 },
    /// The last try was not it either: the flow is done, failed.
    Stopped,
    /// The app's code: the flow is asking the provider, with this.
    Asking { ticket: [u8; 32], ask: Ask },
}

/// What asking the provider takes from a flow.
pub struct Ask {
    pub kind: Kind,
    pub cookie: String,
    pub state: String,
    pub provider_code: String,
    pub purpose: Purpose,
}

impl Flows {
    pub fn remove(&self, ticket: &[u8; 32]) -> Option<Flow> {
        let (_, flow) = self.by_ticket.remove(ticket)?;
        self.by_state.remove(&flow.state);
        Some(flow)
    }

    fn ticket_of(&self, oauth_state: &str) -> Option<[u8; 32]> {
        self.by_state.get(oauth_state).map(|t| *t)
    }

    /// Where the flow under `ticket` is, if there is one.
    pub fn progress(&self, ticket: &[u8; 32]) -> Option<Progress> {
        self.by_ticket.get(ticket).map(|f| Progress {
            live: f.started.elapsed() <= FLOW_LIFE,
            done: matches!(f.stage, Stage::Done(_)),
        })
    }

    /// The provider sent the browser back to `slug`'s address, with its `code` or with none:
    /// the person said no there. Asks the provider nothing yet: that waits for the person to
    /// type the app's code. The page's key goes only to a request bringing the provider's code.
    pub fn back(&self, oauth_state: &str, slug: &str, code: Option<String>) -> Returned {
        let Some(ticket) = self.ticket_of(oauth_state) else {
            return Returned::Ended;
        };
        let Some(mut flow) = self.by_ticket.get_mut(&ticket) else {
            return Returned::Ended;
        };
        if slug != flow.kind.slug() || flow.started.elapsed() > FLOW_LIFE {
            return Returned::Ended;
        }
        match code {
            // A reload, or one more fetch of the same address: the same page, key and all
            Some(code)
                if matches!(&flow.stage, Stage::Back { provider_code, .. }
                    if util::ct_eq(provider_code, &code)) => {}
            // Back from the provider, or back again after approving once more. The key
            // goes with this code and no other, so holding `state` never gets the key to
            // a code somebody else brought.
            Some(code) if matches!(flow.stage, Stage::Open | Stage::Back { .. }) => {
                flow.stage = Stage::Back {
                    provider_code: code,
                    page_key: util::b64u(&rand::random::<[u8; 32]>()),
                };
            }
            // Said no at the provider
            None if matches!(flow.stage, Stage::Open) => {
                flow.stage = Stage::Done(Outcome::Failed("Cancelled at the provider.".into()));
                return Returned::Cancelled;
            }
            _ => return Returned::Ended,
        }
        let Stage::Back { page_key, .. } = &flow.stage else {
            return Returned::Ended;
        };
        Returned::AskCode {
            state: flow.state.clone(),
            page_key: page_key.clone(),
        }
    }

    /// The person typed `typed` on the page that holds `key`, or `cancelled` there.
    pub fn typed(&self, oauth_state: &str, key: &str, typed: &str, cancelled: bool) -> Typed {
        let Some(ticket) = self.ticket_of(oauth_state) else {
            return Typed::Ended;
        };
        let Some(mut flow) = self.by_ticket.get_mut(&ticket) else {
            return Typed::Ended;
        };
        let Stage::Back {
            provider_code,
            page_key,
        } = &flow.stage
        else {
            return Typed::Ended;
        };
        // Whoever started this holds the state and the code, and may not be the person
        // at the provider. Changes nothing, and reads like a flow not back yet.
        if !util::ct_eq(page_key, key) {
            return Typed::Ended;
        }
        let provider_code = provider_code.clone();
        if cancelled {
            flow.stage = Stage::Done(Outcome::Failed("Cancelled on the sign-in page.".into()));
            return Typed::Cancelled;
        }
        if !util::ct_eq(&flow.code, typed) {
            flow.tries += 1;
            if flow.tries < TRIES {
                return Typed::Wrong {
                    state: flow.state.clone(),
                    left: TRIES - flow.tries,
                };
            }
            // A person reads the code off their app; three wrong ones are someone without it
            flow.stage = Stage::Done(Outcome::Failed(
                "The code typed on the page was not the one this app showed.".into(),
            ));
            return Typed::Stopped;
        }
        flow.stage = Stage::Asking;
        Typed::Asking {
            ticket,
            ask: Ask {
                kind: flow.kind,
                cookie: flow.cookie.clone(),
                state: flow.state.clone(),
                provider_code,
                purpose: flow.purpose,
            },
        }
    }

    /// What the provider's code came to, if the flow is still there.
    pub fn done(&self, ticket: &[u8; 32], outcome: Outcome) {
        if let Some(mut flow) = self.by_ticket.get_mut(ticket) {
            flow.stage = Stage::Done(outcome);
        }
    }

    /// Drops what timed out, and makes room in a full table.
    ///
    /// shortcut: a sign-in nobody came back for leaves its l4f session to l4f's
    /// idle sweep, like one a crash left behind; ended here if that ever matters.
    pub fn sweep(&self) {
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
    pub fn admit(&self, ip: IpAddr) -> bool {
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
    pub fn flow_begin(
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
