//! The web page a provider sign-in opens on the relay: a form and nothing else, sent to the
//! provider and taken back from it.

use super::*;
use crate::accounts::db::provider::{
    kind_from, Outcome, Purpose, Stage, CALLBACK_PREFIX, CONFIRM_PATH, ENDED, FLOW_LIFE,
};

/// Wrong codes the page takes before it stops the sign-in. Typed, a slip is likelier than a
/// tap's; a guess still lands three times in a million.
const TRIES: u8 = 3;

// ── The web page ──────────────────────────────────────────────────────────

/// Sent instead of the web client's policy: a form, and nothing else.
const PAGE_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; \
    frame-ancestors 'none'; base-uri 'none'";
const PAGE_STYLE: &str = "body{font:18px system-ui,sans-serif;max-width:32rem;margin:15vh auto;\
    padding:0 1.5rem;background:#101215;color:#e8e8e6}\
    button,input{font:600 1.1rem system-ui,sans-serif;padding:.8rem 1.2rem;margin:.3rem 0;\
    border-radius:.6rem;border:1px solid #555;background:#1b1e23;color:inherit}\
    button{cursor:pointer}button[name=none]{font-weight:400}\
    input{display:block;box-sizing:border-box;width:100%;max-width:14rem;\
    font:600 1.8rem ui-monospace,monospace;letter-spacing:.3rem}\
    .wrong{color:#ff9b8f}p{line-height:1.5}";

fn page(status: StatusCode, title: &str, body: &str) -> Response<Full<Bytes>> {
    let html = format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{title}</title><style>{PAGE_STYLE}</style></head>\
         <body><h1>{title}</h1>{body}</body></html>"
    );
    let mut resp = Response::new(Full::new(Bytes::from(html)));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(PAGE_CSP),
    );
    // The address holds the provider's code
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn ended_page() -> Response<Full<Bytes>> {
    page(
        StatusCode::GONE,
        "This sign-in has ended",
        &format!("<p>{ENDED}</p>"),
    )
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query
        .split('&')
        .find_map(|p| p.strip_prefix(key)?.strip_prefix('='))
}

/// `state`, `code` and `error` as a provider sends them: URL-safe, or escaped by
/// it. Anything else on this page comes from the relay.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if let Some(v) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `GET /account/oauth/<provider>/cb`: the provider sent the browser back. Asks
/// the provider nothing yet: that waits for the person to type the code. The page's
/// key goes only to a request bringing the provider's code.
pub fn callback(state: &ServerState, path: &str, query: &str) -> Response<Full<Bytes>> {
    let Some(relay) = state.accounts.as_ref() else {
        return ended_page();
    };
    let Some(oauth_state) = query_param(query, "state").map(percent_decode) else {
        return ended_page();
    };
    let Some(ticket) = relay.providers.by_state.get(&oauth_state).map(|t| *t) else {
        return ended_page();
    };
    let Some(mut flow) = relay.providers.by_ticket.get_mut(&ticket) else {
        return ended_page();
    };
    let slug = path
        .strip_prefix(CALLBACK_PREFIX)
        .and_then(|p| p.strip_suffix("/cb"))
        .unwrap_or_default();
    if slug != flow.kind.slug() || flow.started.elapsed() > FLOW_LIFE {
        return ended_page();
    }
    match query_param(query, "code").map(percent_decode) {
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
            return page(
                StatusCode::OK,
                "Sign-in cancelled",
                "<p>Nothing happened. You can close this page.</p>",
            );
        }
        _ => return ended_page(),
    }
    let Stage::Back { page_key, .. } = &flow.stage else {
        return ended_page();
    };
    code_page(relay, &flow.state, page_key, None)
}

/// The page that asks for the code the app shows: typed, so a person who does not see it in
/// their app has nothing to pick from (a careless tap among three passed one time in three).
/// `left`: the tries left after a code that was not it.
fn code_page(
    relay: &Relay,
    oauth_state: &str,
    page_key: &str,
    left: Option<u8>,
) -> Response<Full<Bytes>> {
    let host = relay
        .accounts
        .host
        .config()
        .oauth_base_url
        .split("://")
        .nth(1)
        .unwrap_or_default()
        .to_string();
    let (status, note) = match left {
        None => (StatusCode::OK, String::new()),
        Some(left) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "<p class=\"wrong\">That was not the code. Check your app and type it again \
                 ({left} {} left).</p>",
                if left == 1 { "try" } else { "tries" }
            ),
        ),
    };
    page(
        status,
        "Type the code your app shows",
        &format!(
            "<p>Signing in to VoIPC on <b>{host}</b>. Your VoIPC app shows a six-digit code: \
             type it here.</p>{note}\
             <form method=\"post\" action=\"{CONFIRM_PATH}\">\
             <input type=\"hidden\" name=\"state\" value=\"{oauth_state}\">\
             <input type=\"hidden\" name=\"key\" value=\"{key}\">\
             <input name=\"pick\" inputmode=\"numeric\" autocomplete=\"one-time-code\" \
             maxlength=\"7\" required autofocus aria-label=\"The code your app shows\">\
             <button>Continue</button> \
             <button name=\"none\" value=\"1\" formnovalidate>Cancel</button></form>\
             <p>If you did not start this in your own app, close this page: someone may be \
             trying to sign in as you.</p>",
            oauth_state = html_attr(oauth_state),
            key = html_attr(page_key),
        ),
    )
}

/// `state` is the relay's own, base64url: this is the backstop.
fn html_attr(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect()
}

/// `POST /account/oauth/confirm`: the person typed the code, or cancelled.
pub async fn confirm(state: &Arc<ServerState>, body: &[u8], ip: IpAddr) -> Response<Full<Bytes>> {
    let Some(relay) = state.accounts.clone() else {
        return ended_page();
    };
    let form = String::from_utf8_lossy(body);
    let Some(oauth_state) = query_param(&form, "state") else {
        return ended_page();
    };
    // Only its digits: "123 456" is the code too
    let typed: String = query_param(&form, "pick")
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect();
    let cancelled = query_param(&form, "none").is_some();
    let key = query_param(&form, "key").unwrap_or_default();
    let Some(ticket) = relay.providers.by_state.get(oauth_state).map(|t| *t) else {
        return ended_page();
    };
    let taken = {
        let Some(mut flow) = relay.providers.by_ticket.get_mut(&ticket) else {
            return ended_page();
        };
        let Stage::Back {
            provider_code,
            page_key,
        } = &flow.stage
        else {
            return ended_page();
        };
        // Whoever started this holds the state and the code, and may not be the person
        // at the provider. Changes nothing, and reads like a flow not back yet.
        if !util::ct_eq(page_key, key) {
            return ended_page();
        }
        let provider_code = provider_code.clone();
        if cancelled {
            flow.stage = Stage::Done(Outcome::Failed("Cancelled on the sign-in page.".into()));
            return page(
                StatusCode::OK,
                "Sign-in cancelled",
                "<p>Nothing happened. You can close this page.</p>",
            );
        }
        if !util::ct_eq(&flow.code, &typed) {
            flow.tries += 1;
            if flow.tries < TRIES {
                let (oauth_state, left) = (flow.state.clone(), TRIES - flow.tries);
                return code_page(&relay, &oauth_state, key, Some(left));
            }
            // A person reads the code off their app; three wrong ones are someone without it
            flow.stage = Stage::Done(Outcome::Failed(
                "The code typed on the page was not the one this app showed.".into(),
            ));
            return page(
                StatusCode::FORBIDDEN,
                "That was not the code",
                "<p>This sign-in has been stopped. If you started it, start again in the app. If \
                 you did not, someone may be trying to sign in as you.</p>",
            );
        }
        flow.stage = Stage::Asking;
        (
            flow.kind,
            flow.cookie.clone(),
            flow.state.clone(),
            provider_code,
            flow.purpose,
        )
    };
    // In its own task: a browser that goes away mid-way (a closed tab, a phone off its
    // network) drops this request, and with it the flow stayed Asking until it expired (W2-19)
    let state = state.clone();
    tokio::spawn(async move { exchange(&state, &relay, ticket, taken, ip).await })
        .await
        .unwrap_or_else(|_| ended_page())
}

/// What the provider's code comes to, past the tap.
async fn exchange(
    state: &Arc<ServerState>,
    relay: &Arc<Relay>,
    ticket: [u8; 32],
    taken: (Kind, String, String, String, Purpose),
    ip: IpAddr,
) -> Response<Full<Bytes>> {
    let (kind, cookie, oauth_state, provider_code, purpose) = taken;
    let ctx = relay.ctx(ip, "web");
    match purpose {
        Purpose::SignIn => {
            let outcome = relay
                .accounts
                .oauth_finish(&ctx, kind, &cookie, &oauth_state, &provider_code, None)
                .await;
            let outcome = match outcome {
                Ok((SocialOutcome::Signed(step), _)) => Outcome::Signed(step),
                Ok((SocialOutcome::Signup { cookie }, _)) => Outcome::Signup { cookie },
                Ok((SocialOutcome::NoAccount { cookie }, _)) => Outcome::NoAccount { cookie },
                Ok(_) => Outcome::Failed("unexpected sign-in step".into()),
                // Not "wrong password", on a page that asked for none. An imported ban, or
                // a disabled account
                Err(l4f_accounts::service::Error::BadLogin) => {
                    Outcome::Failed("That account cannot sign in here.".into())
                }
                Err(e) => Outcome::Failed(e.message().to_string()),
            };
            let failed = match &outcome {
                Outcome::Failed(reason) => Some(reason.clone()),
                _ => None,
            };
            if let Some(mut flow) = relay.providers.by_ticket.get_mut(&ticket) {
                flow.stage = Stage::Done(outcome);
            }
            match failed {
                Some(reason) => did_not_work(&reason),
                None => back_to_the_app(),
            }
        }
        Purpose::Account { session_id } => {
            relay.providers.remove(&ticket);
            let done = finish_for_account(
                state,
                relay,
                session_id,
                kind,
                &cookie,
                &oauth_state,
                &provider_code,
                ip,
            )
            .await;
            match done {
                Ok(()) => back_to_the_app(),
                Err(reason) => did_not_work(&reason),
            }
        }
    }
}

fn did_not_work(reason: &str) -> Response<Full<Bytes>> {
    page(
        StatusCode::OK,
        "That did not work",
        &format!("<p>{}</p>", html_text(reason)),
    )
}

/// A link or proof whose connection ended before the tap: a phone's app goes to sleep
/// while the browser is up, and comes back as a new session.
pub(crate) const APP_GONE: &str =
    "The app was no longer connected, so nothing changed. Start again in the app.";

fn html_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn back_to_the_app() -> Response<Full<Bytes>> {
    page(
        StatusCode::OK,
        "Done",
        "<p>You can close this page and go back to the app.</p>",
    )
}

/// A signed-in connection's link or proof. What it comes to reaches the connection,
/// and the page: `Err` is what to show there, since "Done" over nothing done misleads
/// (W2-20). With the connection gone the provider is not asked at all.
#[allow(clippy::too_many_arguments)]
async fn finish_for_account(
    state: &Arc<ServerState>,
    relay: &Arc<Relay>,
    session_id: u32,
    kind: Kind,
    cookie: &str,
    oauth_state: &str,
    provider_code: &str,
    ip: IpAddr,
) -> Result<(), String> {
    let session = state.sessions.get(&session_id).and_then(|s| {
        s.account
            .as_ref()
            .map(|a| (a.user.clone(), a.info.clone(), s.control_tx.clone()))
    });
    let Some((user, info, tx)) = session else {
        return Err(APP_GONE.into());
    };
    let ctx = relay.ctx(ip, "web");
    let done = relay
        .accounts
        .oauth_finish(
            &ctx,
            kind,
            cookie,
            oauth_state,
            provider_code,
            Some((&user, &info)),
        )
        .await;
    let (answer, out) = match done {
        Ok((SocialOutcome::Linked, _)) => (
            AccountReply::ProviderDone {
                kind: kind_from(kind),
                link: true,
            },
            Ok(()),
        ),
        Ok((SocialOutcome::SteppedUp(fresh), _)) => {
            put_session(state, session_id, fresh);
            (
                AccountReply::ProviderDone {
                    kind: kind_from(kind),
                    link: false,
                },
                Ok(()),
            )
        }
        Ok(_) => {
            let why = "unexpected sign-in step";
            (refused("ProviderStart", why), Err(why.to_string()))
        }
        Err(e) => (
            refused("ProviderStart", e.message()),
            Err(e.message().to_string()),
        ),
    };
    let _ = voipc_relay_control::send_msg(&tx, &ServerMessage::Account(answer));
    out
}

/// A step-up gave this session a new token; the old one no longer resolves, so
/// `revalidate` would end this connection.
fn put_session(state: &ServerState, session_id: u32, fresh: NewSession) {
    if let Some(a) = state
        .sessions
        .get_mut(&session_id)
        .as_mut()
        .and_then(|s| s.account.as_mut())
    {
        a.token = fresh.token;
        a.info = fresh.info;
    }
}

#[cfg(test)]
mod tests {
    /// W3-35: anyone on the internet reaches these at `/account/oauth/`, and no fuzz target
    /// can, the relay being a binary. Many generated inputs instead: no panic, a value is
    /// a piece of what came, and text with no `%` decodes to itself.
    #[test]
    fn the_callbacks_query_reading_takes_anything() {
        let alphabet: Vec<char> = "%=&ab09AF-_.~+/?é漢😀\u{0}".chars().collect();
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..20_000 {
            let len = (next() % 24) as usize;
            let s: String = (0..len)
                .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
                .collect();
            let decoded = super::percent_decode(&s);
            if !s.contains('%') {
                assert_eq!(decoded, s);
            }
            for key in ["state", "code", "a", ""] {
                if let Some(v) = super::query_param(&s, key) {
                    assert!(s.contains(v), "{s:?} {key:?} {v:?}");
                }
            }
        }
        assert_eq!(super::percent_decode("a%20b%zz%"), "a b%zz%");
        assert_eq!(super::query_param("x=1&code=ab%2F", "code"), Some("ab%2F"));
    }
}
