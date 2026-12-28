//! Bans that outlive a restart (1.0, A5). An address ban matches the address
//! as the connection limits see it (an IPv4 address, or an IPv6 /64); an
//! account ban matches the account wherever it signs in from.
//!
//! With accounts the list lives in the database (`voipc_bans`), which holds
//! a keyed hash of each address, never the address. A relay without accounts
//! has no database and no key: it keeps `bans.json` (0600) next to
//! `channels.json`, with the plain addresses. Either way the list is read at
//! start and again every `REVALIDATE_MINUTES`, which is how a ban made from
//! the shell (`voipc-server ban …`) reaches a running server.

use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use voipc_protocol::messages::ServerMessage;
use voipc_protocol::types::BanInfo;

use crate::state::ServerState;

use crate::accounts::db::bans::next_id;
pub use crate::accounts::db::bans::{Ban, Key};

/// What gets banned.
pub enum Target {
    Addr(IpAddr),
    Account([u8; 16]),
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// The address's key: an HMAC under the relay's ban key (from the accounts
/// master key) or, without accounts, a key made at start (`bans.json` holds
/// the addresses, so nothing stored depends on it).
pub fn addr_key(state: &ServerState, ip: IpAddr) -> [u8; 32] {
    let secret = state
        .accounts
        .as_ref()
        .map_or(&state.ban_salt[..], |r| r.ban_key());
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret);
    ring::hmac::sign(&key, voipc_relay_rate::limit_key(ip).to_string().as_bytes())
        .as_ref()
        .try_into()
        .expect("32 bytes")
}

fn key_of(state: &ServerState, target: &Target) -> Key {
    match target {
        Target::Addr(ip) => Key::Addr(addr_key(state, *ip)),
        Target::Account(a) => Key::Account(*a),
    }
}

/// The ban `key` falls under now, if any.
fn active(state: &ServerState, key: &Key) -> Option<Ban> {
    state
        .bans
        .get(key)
        .map(|b| b.clone())
        .filter(|b| b.active(now_secs()))
}

/// The ban `account` is under now, if any.
pub fn account_ban(state: &ServerState, account: [u8; 16]) -> Option<Ban> {
    active(state, &Key::Account(account))
}

/// The running ban of an address whoever went by `name` was banned from, if any, as
/// this reader knows it (`Ban::name_for`).
pub fn address_ban_as(state: &ServerState, name: &str, admin: bool) -> Option<Ban> {
    let now = now_secs();
    state
        .bans
        .iter()
        .find(|e| {
            let b = e.value();
            matches!(e.key(), Key::Addr(_)) && b.name_for(admin) == name && b.active(now)
        })
        .map(|e| e.value().clone())
}

/// At accept: an address ban refuses at once on a relay without accounts.
/// With accounts it waits for the sign-in, since someone holding a role here
/// gets past an address ban (people share addresses; 1.0 audit H1-07).
pub fn refused_at_accept(state: &ServerState, ip: IpAddr) -> bool {
    state.accounts.is_none()
        && !state.bans.is_empty()
        && active(state, &Key::Addr(addr_key(state, ip))).is_some()
}

/// Whether an address ban of someone at `target` would also shut out the admin at `admin`. Without
/// accounts nobody holds a role that gets past one, so the admin would be dropped at every
/// connection from then on, with only the server's shell to lift it.
pub fn shuts_out(state: &ServerState, target: IpAddr, admin: IpAddr) -> bool {
    use voipc_relay_rate::limit_key;
    state.accounts.is_none() && limit_key(target) == limit_key(admin)
}

/// Why a connection may not stay: its account's ban, else its address's,
/// unless the account (`account`: its id, and whether it holds a role here)
/// holds a role.
pub fn refusal(
    state: &ServerState,
    ip: IpAddr,
    account: Option<([u8; 16], bool)>,
) -> Option<String> {
    if state.bans.is_empty() {
        return None;
    }
    if let Some(b) = account.and_then(|(id, _)| active(state, &Key::Account(id))) {
        return Some(format!(
            "This account is banned from this server: {}{}",
            b.reason,
            until(&b)
        ));
    }
    if account.is_some_and(|(_, role)| role) {
        return None;
    }
    active(state, &Key::Addr(addr_key(state, ip)))
        .map(|b| format!("You are banned from this server: {}{}", b.reason, until(&b)))
}

fn until(b: &Ban) -> String {
    match b.expires_at.map(|t| t - now_secs()) {
        None => String::new(),
        Some(s) if s < 3600 => format!(" (for {} more minutes)", (s / 60).max(1)),
        Some(s) if s < 2 * 86400 => format!(" (for {} more hours)", s / 3600),
        Some(s) => format!(" (for {} more days)", s / 86400),
    }
}

/// Bans `target` for `duration` (None = permanent) and keeps it. Replaces an
/// earlier ban of the same address or account.
pub async fn add(
    state: &ServerState,
    target: Target,
    label: &str,
    reason: &str,
    by: &str,
    duration: Option<Duration>,
) -> Result<Ban> {
    add_as(state, target, label, None, reason, by, duration).await
}

/// `add`, with the pseudonym behind an admin's `label` (`Ban::alias`).
pub async fn add_as(
    state: &ServerState,
    target: Target,
    label: &str,
    alias: Option<&str>,
    reason: &str,
    by: &str,
    duration: Option<Duration>,
) -> Result<Ban> {
    let now = now_secs();
    let key = key_of(state, &target);
    let mut ban = Ban {
        id: 0,
        label: label.chars().take(64).collect(),
        reason: reason.chars().take(200).collect(),
        by: by.chars().take(64).collect(),
        created_at: now,
        expires_at: duration.map(|d| now.saturating_add(d.as_secs().min(i64::MAX as u64) as i64)),
        addr: None,
        alias: alias.map(|a| a.chars().take(64).collect()),
    };
    let _turn = state.ban_turn.lock().await;
    if let Some(relay) = &state.accounts {
        ban.id = relay.ban_put(&key, &ban).await?;
    } else {
        let Target::Addr(ip) = target else {
            anyhow::bail!("this server has no accounts")
        };
        ban.addr = Some(voipc_relay_rate::limit_key(ip));
        let _held = state.bans_writer.lock().unwrap_or_else(|p| p.into_inner());
        let mut list = read_file(state)?;
        list.retain(|b| b.addr != ban.addr);
        ban.id = next_id(list.iter().map(|b| b.id).max().unwrap_or(0));
        list.push(ban.clone());
        write_file(state, &list)?;
    }
    if let Err(e) = in_force(state, key, ban.clone()).await {
        tracing::warn!("taking a banned account out of the channel logs: {e:#}");
    }
    Ok(ban)
}

/// `ban` holds from here on, and an account it covers is out of every channel's log. In this
/// order: its app may ask for a seat until its connection ends, and either finds the ban
/// (`on_log_join`) or loses the seat here.
async fn in_force(state: &ServerState, key: Key, ban: Ban) -> Result<()> {
    state.bans.insert(key, ban);
    if let (Some(relay), Key::Account(account)) = (&state.accounts, &key) {
        relay.ban_out_of_logs(account).await?;
    }
    Ok(())
}

/// Lifts ban `id`. Whether there was one.
pub async fn remove(state: &ServerState, id: u64) -> Result<bool> {
    let _turn = state.ban_turn.lock().await;
    let found = if let Some(relay) = &state.accounts {
        relay.ban_delete(id).await?
    } else {
        let _held = state.bans_writer.lock().unwrap_or_else(|p| p.into_inner());
        let mut list = read_file(state)?;
        let before = list.len();
        list.retain(|b| b.id != id);
        write_file(state, &list)?;
        list.len() != before
    };
    let was_here = state
        .bans
        .iter()
        .find(|e| e.value().id == id)
        .map(|e| *e.key());
    if let Some(key) = was_here {
        state.bans.remove(&key);
    }
    Ok(found || was_here.is_some())
}

/// What goes when ban `id` is lifted: an account's takes the address's with it that was made in
/// the same step (`session::admin::handle_admin_kick`), which would go on keeping them out. Not
/// the other way round: an address may be other people's too, and letting them in again must not
/// let in the one who was banned.
pub fn with_its_half(state: &ServerState, id: u64) -> Vec<(Key, Ban)> {
    let all = || state.bans.iter().map(|e| (*e.key(), e.value().clone()));
    let Some((key, ban)) = all().find(|(_, b)| b.id == id) else {
        return Vec::new();
    };
    // The two are written one after the other: a second apart where the database is slow
    let half = all().find(|(k, b)| {
        matches!((&key, k), (Key::Account(_), Key::Addr(_)))
            && (&b.label, &b.alias, &b.by, &b.reason)
                == (&ban.label, &ban.alias, &ban.by, &ban.reason)
            && b.expires_at.is_some() == ban.expires_at.is_some()
            && b.created_at.abs_diff(ban.created_at) <= 5
    });
    std::iter::once((key, ban)).chain(half).collect()
}

/// What these halves of one ban are of, in the moderation log's words.
pub fn covers(halves: &[(Key, Ban)]) -> &'static str {
    match halves {
        [(Key::Account(_), _)] => "account",
        [(Key::Addr(_), _)] => "address",
        _ => "address and account",
    }
}

/// The active bans, accounts first, newest first within each.
pub fn list(state: &ServerState) -> Vec<BanInfo> {
    list_for(state, true)
}

/// The same for one reader (`Ban::name_for`). In a fixed order: a page is an offset into it,
/// and many bans can share a second.
pub fn list_for(state: &ServerState, admin: bool) -> Vec<BanInfo> {
    let now = now_secs();
    let mut bans: Vec<BanInfo> = state
        .bans
        .iter()
        .filter(|e| e.value().active(now))
        .map(|e| {
            let b = e.value();
            BanInfo {
                id: b.id,
                account: matches!(e.key(), Key::Account(_)),
                label: b.name_for(admin).to_string(),
                reason: b.reason.clone(),
                by: b.by.clone(),
                created_at: b.created_at.max(0) as u64,
                expires_in_secs: b.expires_at.map(|t| (t - now).max(0) as u64),
            }
        })
        .collect();
    bans.sort_by(|a, b| {
        b.account
            .cmp(&a.account)
            .then(b.created_at.cmp(&a.created_at))
            .then(b.id.cmp(&a.id))
    });
    bans
}

/// Rows a page of the list holds at most. `PAGE_BYTES` usually comes first only for long
/// reasons.
const PAGE_ROWS: usize = 100;
/// Well under a frame, as the logs' pages are, with room for the rest of the message.
const PAGE_BYTES: usize = 44 * 1024;
/// A search no name is longer than. It comes back in the answer, which has to fit a frame.
const SEARCH_CHARS: usize = 128;

/// The answer to `AdminBansPage`: what this reader's list shows under `search`, by the name a
/// row shows and never the one behind it, from `offset`. `search` is not kept or logged.
pub fn page(state: &ServerState, admin: bool, search: &str, offset: u32) -> ServerMessage {
    let search: String = search.chars().take(SEARCH_CHARS).collect();
    let needle = search.to_lowercase();
    let found: Vec<BanInfo> = list_for(state, admin)
        .into_iter()
        .filter(|b| b.label.to_lowercase().contains(&needle))
        .collect();
    let total = found.len() as u32;
    let mut bytes = 0;
    let bans = found
        .into_iter()
        .skip(offset as usize)
        .take(PAGE_ROWS)
        .enumerate()
        .take_while(|(i, ban)| {
            bytes += postcard::to_allocvec(ban).map_or(PAGE_BYTES, |row| row.len());
            *i == 0 || bytes <= PAGE_BYTES
        })
        .map(|(_, ban)| ban)
        .collect();
    ServerMessage::AdminBansPaged {
        search,
        offset,
        total,
        bans,
    }
}

/// Reads the list again (at start, and every `REVALIDATE_MINUTES`): what the
/// shell added or lifted meanwhile, without the expired ones, which are
/// deleted where they are kept.
pub async fn load(state: &ServerState) -> Result<()> {
    let now = now_secs();
    // At start, before a ban from the shell takes anyone out of the logs: from here the
    // accounts paths tell the group keys who is out (C4)
    if let Some(relay) = &state.accounts {
        relay.bind_gk(&state.gk);
        // The identity resets the shell made (`reclaim`), which reached no group there
        relay.gk_shell_resets().await?;
    }
    let _turn = state.ban_turn.lock().await;
    let fresh: Vec<(Key, Ban)> = if let Some(relay) = &state.accounts {
        relay.ban_rows(now).await?
    } else if state.bans_file.is_some() {
        let _held = state.bans_writer.lock().unwrap_or_else(|p| p.into_inner());
        let list = read_file(state)?;
        let (keep, gone): (Vec<Ban>, Vec<Ban>) = list.into_iter().partition(|b| b.active(now));
        if !gone.is_empty() {
            write_file(state, &keep)?;
        }
        keep.into_iter()
            .filter_map(|b| Some((Key::Addr(addr_key(state, b.addr?)), b)))
            .collect()
    } else {
        Vec::new()
    };
    state.bans.retain(|k, _| fresh.iter().any(|(f, _)| f == k));
    for (key, ban) in fresh {
        if state.bans.contains_key(&key) {
            state.bans.insert(key, ban);
            continue;
        }
        // A ban the shell made left the channels' logs in its own process, and this relay
        // went on letting them join one again until it knew
        if let Err(e) = in_force(state, key, ban).await {
            // Unknown still, so the next read tries again
            state.bans.remove(&key);
            return Err(e);
        }
    }
    Ok(())
}

/// Ends the connections a ban covers now (but `skip`, already told): one the
/// shell added, or one that came in while a sign-in was under way.
pub async fn enforce(state: &Arc<ServerState>, skip: Option<u32>) {
    if state.bans.is_empty() {
        return;
    }
    let covered: Vec<(u32, String)> = state
        .sessions
        .iter()
        .filter(|e| Some(*e.key()) != skip)
        .filter_map(|e| {
            let s = e.value();
            let account = s.account.as_ref().map(|a| (a.user.id.0, s.holds_role()));
            refusal(state, s.peer_ip, account).map(|why| (*e.key(), why))
        })
        .collect();
    for (sid, why) in covered {
        crate::session::eject(state, sid, &why).await;
    }
}

// ── bans.json (relays without accounts) ──

#[derive(Serialize, Deserialize)]
struct File {
    format: u32,
    bans: Vec<Ban>,
}

const FILE_FORMAT: u32 = 1;

fn read_file(state: &ServerState) -> Result<Vec<Ban>> {
    let Some(path) = &state.bans_file else {
        return Ok(Vec::new());
    };
    read_path(path)
}

pub fn read_path(path: &Path) -> Result<Vec<Ban>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let file: File =
        serde_json::from_str(&text).with_context(|| format!("{} does not read", path.display()))?;
    anyhow::ensure!(
        file.format <= FILE_FORMAT,
        "{} was written by a newer VoIPC",
        path.display()
    );
    Ok(file.bans)
}

fn write_file(state: &ServerState, list: &[Ban]) -> Result<()> {
    let Some(path) = &state.bans_file else {
        return Ok(());
    };
    write_path(path, list)
}

pub fn write_path(path: &Path, list: &[Ban]) -> Result<()> {
    let text = serde_json::to_string_pretty(&File {
        format: FILE_FORMAT,
        bans: list.to_vec(),
    })?;
    crate::fsutil::atomic_write(path, text.as_bytes(), true)
        .with_context(|| format!("writing {}", path.display()))
}
