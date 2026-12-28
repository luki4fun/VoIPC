//! `/game/v1/routes`: a game server tells the relay who may hear whom, and the relay turns
//! its buses into routes.

use super::*;
use crate::state::TokenDoor;

pub(super) const GAME_ROUTES_PATH: &str = "/game/v1/routes";

/// Largest routing POST accepted. A full server's worth of ids and buses is a
/// few tens of kilobytes; this is generous and still bounded.
pub(super) const MAX_ROUTES_BODY: usize = 512 * 1024;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RoutesBody {
    /// The channel by name, as the mod names it in `hello`.
    channel: String,
    /// Rises with every POST of one run, so a late one cannot overwrite a
    /// newer one.
    epoch: u64,
    /// This run of the game server. A new one resets `epoch`, so a server
    /// whose epoch is a tick counter can restart without being refused
    /// for ever — and then the channel would quietly fall back to full
    /// fan-out with nothing to notice.
    #[serde(default)]
    boot: String,
    /// How long this answer is good for, capped at `routing::MAX_TTL`.
    #[serde(default = "default_ttl_ms")]
    ttl_ms: u64,
    players: Vec<RoutesPlayer>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RoutesPlayer {
    /// VoIPC user id.
    user: UserId,
    /// Buses this player talks on.
    #[serde(default, rename = "pub")]
    publishes: Vec<String>,
    /// Buses this player listens to.
    #[serde(default, rename = "sub")]
    subscribes: Vec<String>,
}

pub(super) fn default_ttl_ms() -> u64 {
    3_000
}

/// The answer to a request that may not set routes; None for one with the right token.
fn token_refusal(
    state: &ServerState,
    headers: &hyper::HeaderMap,
    peer_ip: std::net::IpAddr,
) -> Option<Response<Full<Bytes>>> {
    let Some(expected) = state.settings.game_token.as_deref() else {
        return Some(plain(StatusCode::NOT_FOUND, "not found"));
    };
    // No token is no guess. A page on any site can send such a POST from its visitor's
    // address, and ten of them would shut the game server there out; one with the header it
    // cannot send without asking first, and this route never says yes to that.
    let Some(presented) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return Some(plain(StatusCode::UNAUTHORIZED, "bad token"));
    };
    if !state.token_guess_allowed(TokenDoor::Game, peer_ip) {
        return Some(plain(
            StatusCode::TOO_MANY_REQUESTS,
            "too many wrong tokens",
        ));
    }
    // Constant time, exactly as the admin token is compared: a timing oracle
    // on this one would hand somebody the ability to silence a channel.
    let ok: bool = {
        use subtle::ConstantTimeEq;
        presented.as_bytes().ct_eq(expected.as_bytes()).into()
    };
    if !ok {
        state.token_guess_failed(TokenDoor::Game, peer_ip);
        return Some(plain(StatusCode::UNAUTHORIZED, "bad token"));
    }
    None
}

pub(super) async fn game_routes(
    req: Request<Incoming>,
    state: &ServerState,
    peer_ip: std::net::IpAddr,
) -> Response<Full<Bytes>> {
    if let Some(refused) = token_refusal(state, req.headers(), peer_ip) {
        return refused;
    }

    let body = match http_body_util::Limited::new(req.into_body(), MAX_ROUTES_BODY)
        .collect()
        .await
    {
        Ok(b) => b.to_bytes(),
        Err(_) => return plain(StatusCode::PAYLOAD_TOO_LARGE, "body too large"),
    };
    let parsed: RoutesBody = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(e) => {
            return owned(
                StatusCode::BAD_REQUEST,
                Bytes::from(format!("bad body: {e}")),
            )
        }
    };
    if let Err(reason) = routes_within_bounds(parsed.players.len(), state.max_users) {
        return plain(StatusCode::BAD_REQUEST, reason);
    }

    let channel_id = {
        let channels = state.channels.read().await;
        match channels
            .iter()
            .find(|(_, ch)| ch.info.name == parsed.channel && ch.info.routed)
        {
            Some((id, _)) => *id,
            None => {
                return plain(
                    StatusCode::NOT_FOUND,
                    "no routed channel by that name — is `routed` on in channels.json?",
                )
            }
        }
    };

    let forwarded = parsed.players.len();
    let routes = resolve(parsed);
    match state
        .routing
        .set_routes(channel_id, routes, tokio::time::Instant::now())
    {
        Ok(()) => {
            state.routing.log_accepted(channel_id);
            owned(StatusCode::OK, Bytes::from(format!("{forwarded} players")))
        }
        // Logged rather than silent: a game server stuck behind its own epoch
        // would otherwise stop enforcing with nothing to see. Once per run of
        // refusals, though — this arrives a few times a second from a remote
        // party, and a line per POST is a log somebody else can grow.
        Err(crate::routing::RoutesError::Stale) => {
            if state.routing.log_refused(channel_id) {
                warn!(
                    channel_id,
                    "game routes refused: epoch is not newer than the one held \
                     (further refusals for this channel are not logged)"
                );
            }
            plain(StatusCode::CONFLICT, "epoch is not newer than the one held")
        }
    }
}

/// Does this body name a plausible number of players?
///
/// [`resolve`] intersects every listener with every speaker, so its cost — and
/// the size of the table it leaves behind — is the square of this number. The
/// body limit alone allows about fifteen thousand of them, which is a quarter of
/// a second of a runtime worker and a gigabyte of sets, per POST, from a party
/// holding nothing but the game token. Nobody can hear more people than the
/// server can hold, so the roster is the bound.
pub(super) fn routes_within_bounds(players: usize, max_users: u32) -> Result<(), &'static str> {
    if players > max_users.max(1) as usize {
        return Err("more players than this server can hold");
    }
    Ok(())
}

/// Turn buses into "who may hear whom", and forget the buses.
///
/// The intersection is the whole model: geometry, radio channels, phone calls
/// and job gating all collapse to "do these two share a bus", which is why the
/// relay can enforce them without being told what any of them are.
pub(super) fn resolve(body: RoutesBody) -> crate::routing::Routes {
    use std::collections::{HashMap, HashSet};
    let bus = |name: &str| -> u64 {
        let digest = <sha2::Sha256 as sha2::Digest>::digest(name.as_bytes());
        u64::from_be_bytes(digest[..8].try_into().expect("sha256 is 32 bytes"))
    };
    let speakers: Vec<(UserId, HashSet<u64>)> = body
        .players
        .iter()
        .map(|p| (p.user, p.publishes.iter().map(|b| bus(b)).collect()))
        .collect();
    let mut hear: HashMap<UserId, HashSet<UserId>> = HashMap::with_capacity(body.players.len());
    for listener in &body.players {
        let subs: HashSet<u64> = listener.subscribes.iter().map(|b| bus(b)).collect();
        let audible = speakers
            .iter()
            .filter(|(uid, pubs)| *uid != listener.user && !subs.is_disjoint(pubs))
            .map(|(uid, _)| *uid)
            .collect();
        hear.insert(listener.user, audible);
    }
    crate::routing::Routes {
        epoch: body.epoch,
        boot: body.boot,
        ttl: std::time::Duration::from_millis(body.ttl_ms),
        hear,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Requests without a token cost the address nothing, and wrong game tokens leave the
    /// admin's door open.
    #[test]
    fn only_a_wrong_token_counts_as_a_guess_and_only_at_its_own_door() {
        let settings = crate::settings::ServerSettings {
            game_token: Some("a-game-token-of-mine".into()),
            ..Default::default()
        };
        let state = ServerState::new(
            &crate::config::ServerConfig::default(),
            settings,
            Vec::new(),
            "test-admin-token".into(),
        );
        let ip = std::net::IpAddr::from([10, 0, 0, 7]);
        let ask = |token: Option<&str>| {
            let mut headers = hyper::HeaderMap::new();
            if let Some(t) = token {
                headers.insert(
                    header::AUTHORIZATION,
                    format!("Bearer {t}").parse().unwrap(),
                );
            }
            token_refusal(&state, &headers, ip).map(|r| r.status())
        };
        for _ in 0..20 {
            assert_eq!(ask(None), Some(StatusCode::UNAUTHORIZED));
        }
        assert_eq!(ask(Some("a-game-token-of-mine")), None, "still let in");
        for _ in 0..10 {
            assert_eq!(ask(Some("wrong")), Some(StatusCode::UNAUTHORIZED));
        }
        assert_eq!(
            ask(Some("a-game-token-of-mine")),
            Some(StatusCode::TOO_MANY_REQUESTS),
            "guessing is still bounded"
        );
        assert!(state.token_guess_allowed(TokenDoor::Admin, ip));
    }
}
