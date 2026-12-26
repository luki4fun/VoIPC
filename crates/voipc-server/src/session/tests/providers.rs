use super::*;
use crate::accounts::db::provider::NOT_YET;
use crate::accounts::provider;
use l4f_accounts::oauth::{Kind, Provider};
use l4f_accounts::service::OAuth;
use std::sync::Mutex;
use voipc_crypto::account::{provider_ask, Method, SignIn, Step};
use voipc_protocol::types::{AccountStart, ProviderKind};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::{Response, StatusCode};
use std::net::Ipv6Addr;
use std::time::Instant;

const LO: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const IDENTITY_OTHER: [u8; 33] = [6; 33];

/// A provider on a local port: any code is good, and it says the person is
/// whoever `subject` holds. Answers each request and closes.
async fn fake_provider() -> (String, Arc<Mutex<String>>) {
    let subject = Arc::new(Mutex::new("1001".to_string()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let who = subject.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let who = who.clone();
            tokio::spawn(async move {
                let mut got = Vec::new();
                let mut chunk = [0u8; 2048];
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut chunk).await {
                        Ok(n) if n > 0 => got.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                let body = if got.starts_with(b"POST") {
                    r#"{"access_token":"at","token_type":"Bearer"}"#.to_string()
                } else {
                    let who = who.lock().unwrap().clone();
                    // "slow-<id>": the provider takes its time over the profile
                    let id = match who.strip_prefix("slow-") {
                        Some(id) => {
                            tokio::time::sleep(Duration::from_millis(300)).await;
                            id.to_string()
                        }
                        None => who,
                    };
                    format!(r#"{{"id":"{id}","username":"dee_d","global_name":"Dee D"}}"#)
                };
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(answer.as_bytes()).await;
            });
        }
    });
    (base, subject)
}

/// A relay with accounts and a Discord application at `fake_provider`.
async fn relay(registration: RegistrationMode) -> (Arc<ServerState>, TempDb, Arc<Mutex<String>>) {
    relay_then(registration, |_, _| {}).await
}

/// `relay`, with `edit` done to its settings first.
async fn relay_then(
    registration: RegistrationMode,
    edit: impl FnOnce(&mut ServerConfig, &mut ServerSettings),
) -> (Arc<ServerState>, TempDb, Arc<Mutex<String>>) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (base, subject) = fake_provider().await;
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.accounts.registration = registration;
    config.accounts.public_url = "https://voice.example".into();
    let mut settings = ServerSettings::default();
    edit(&mut config, &mut settings);
    let db = TempDb(std::env::temp_dir().join(format!(
        "voipc-relay-{}.db",
        hex::encode(rand::random::<[u8; 8]>())
    )));
    let store = l4f_accounts::store::Store::connect(&format!("sqlite://{}", db.0.display()))
        .await
        .unwrap();
    let mut discord = Provider::new(Kind::Discord, "client".into(), "secret".into());
    discord.authorize_url = format!("{base}/authorize");
    discord.token_url = format!("{base}/token");
    discord.profile_url = format!("{base}/profile");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let relay = crate::accounts::Relay::open_with(&config.accounts, store, &[9u8; 32])
        .await
        .unwrap()
        .with_providers(OAuth::new(http, vec![discord]));
    let mut state = ServerState::new(&config, settings, Vec::new(), "test-admin-token".into());
    state.accounts = Some(Arc::new(relay));
    (Arc::new(state), db, subject)
}

fn relay_of(state: &ServerState) -> &crate::accounts::Relay {
    state.accounts.as_deref().unwrap()
}

/// `AccountStart::Provider`: the page, the code, the ticket.
/// An app works out its code only from l4f's own form of the page (rc.2 device run: a
/// server in between added to the address until the two codes agreed). Every address l4f
/// writes, for each provider and id shape, asking again or not, is in that form.
#[test]
fn every_page_l4f_writes_is_one_an_app_works_its_code_out_from() {
    use l4f_accounts::oauth::{authorize_url, Flow};
    let google = "123456789012-abcdefghij0123456789abcdefghij01.apps.googleusercontent.com";
    for (kind, id) in [
        (Kind::Discord, "1234567890123456789"),
        (Kind::Google, google),
        (Kind::Facebook, "1234567890123456"),
        (Kind::Discord, "client"),
    ] {
        let p = Provider::new(kind, id.into(), "secret".into());
        for reauth in [false, true] {
            for redirect in [
                "https://voipc.example.org/account/oauth/discord/cb",
                "https://[2001:db8::1]:8443/account/oauth/google/cb",
            ] {
                let url = authorize_url(&p, redirect, &Flow::new(), reauth);
                assert!(voipc_crypto::account::provider_page_exact(&url), "{url}");
            }
        }
    }
}

async fn open_page(state: &Arc<ServerState>) -> (String, String, Vec<u8>) {
    open_page_from(state, LO).await.expect("no page to open")
}

/// `open_page` from `ip`, or why not.
async fn open_page_from(
    state: &Arc<ServerState>,
    ip: IpAddr,
) -> Result<(String, String, Vec<u8>), String> {
    let first = provider_ask(
        AccountStart::Provider {
            kind: ProviderKind::Discord,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    let mut c = open_raw_from(state, &first, ip).await;
    match c.next().await {
        Some(ServerMessage::AuthStep(AuthStep::OpenBrowser { url, code, ticket })) => {
            // W1-24: what an app derives from its own end of this connection, and only
            // from an address in l4f's own form (rc.2 device run)
            assert_eq!(
                code,
                voipc_crypto::bind::provider_code(&TEST_BIND, url.as_bytes())
            );
            // (the stand-in provider's page has its own address; the query is the relay's)
            let real = format!(
                "https://discord.com/oauth2/authorize?{}",
                url.split_once('?').map_or("", |(_, q)| q)
            );
            assert!(voipc_crypto::account::provider_page_exact(&real), "{url}");
            Ok((url, code, ticket))
        }
        Some(ServerMessage::AuthError { reason }) => Err(reason),
        other => panic!("{other:?}"),
    }
}

/// `AccountStart::ProviderStatus`.
async fn status(state: &Arc<ServerState>, ticket: &[u8]) -> bool {
    let first = provider_ask(
        AccountStart::ProviderStatus {
            ticket: ticket.to_vec(),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    let mut c = open_raw(state, &first).await;
    match c.next().await {
        Some(ServerMessage::AuthStep(AuthStep::ProviderReady)) => true,
        Some(ServerMessage::AuthStep(AuthStep::ProviderPending)) => false,
        other => panic!("{other:?}"),
    }
}

fn state_in(url: &str) -> &str {
    url.split(['?', '&'])
        .find_map(|p| p.strip_prefix("state="))
        .unwrap()
}

/// The provider sends a browser back with `code`.
fn back(state: &ServerState, s: &str, code: &str) -> Response<Full<Bytes>> {
    provider::page::callback(
        state,
        "/account/oauth/discord/cb",
        &format!("state={s}&code={code}"),
    )
}

/// The hidden field in the page a browser came back to.
async fn page_key(page: Response<Full<Bytes>>) -> String {
    let body = page.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&body)
        .split("name=\"key\" value=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("a page with a key")
        .to_string()
}

async fn tap(state: &Arc<ServerState>, form: &str) -> StatusCode {
    provider::page::confirm(state, form.as_bytes(), LO)
        .await
        .status()
}

/// The browser: back from the provider, and `pick` tapped.
async fn browser(state: &Arc<ServerState>, url: &str, pick: &str) -> StatusCode {
    let s = state_in(url);
    let came_back = back(state, s, "abc");
    assert_eq!(came_back.status(), StatusCode::OK);
    let key = page_key(came_back).await;
    tap(state, &format!("state={s}&pick={pick}&key={key}")).await
}

/// What the person chooses at `Step::ProviderChoice`.
enum Choice {
    Claim,
    Recovery([u8; 32]),
}

/// Runs the client's machine through a provider's sign-in.
async fn sign_in(
    state: &Arc<ServerState>,
    ticket: Vec<u8>,
    choice: Choice,
) -> Result<(Client, voipc_crypto::account::SignedIn), String> {
    sign_in_with(state, ticket, None, choice, &["deedee"]).await
}

/// With an invite, and the names to try in turn when asked for one.
async fn sign_in_with(
    state: &Arc<ServerState>,
    ticket: Vec<u8>,
    invite: Option<&str>,
    choice: Choice,
    names: &[&str],
) -> Result<(Client, voipc_crypto::account::SignedIn), String> {
    let mut names = names.iter();
    let (mut m, first) = SignIn::start(
        "",
        Method::Provider {
            ticket,
            invite: invite.map(String::from),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(state, &first).await;
    let mut shown = None;
    loop {
        let msg = c.next().await.ok_or("closed")?;
        if matches!(
            msg,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        ) {
            let mut signed = m.finish()?;
            signed.recovery = shown;
            return Ok((c, signed));
        }
        let mut steps = m.on_message(&msg)?;
        while !steps.is_empty() {
            match steps.remove(0) {
                Step::Send(out) => c.send(&out).await,
                Step::Keys => {
                    let ik = m.identity().unwrap().public_key().serialize().to_vec();
                    let b = PreKeyBundleData {
                        identity_key: ik,
                        ..bundle()
                    };
                    c.send(&m.keys(b)).await;
                }
                Step::ProviderSignup { .. } => {
                    let name = names.next().ok_or("asked for one name too many")?;
                    let out = m.provider_signup(name)?;
                    c.send(&out).await;
                }
                Step::ProviderChoice { .. } => {
                    steps = match &choice {
                        Choice::Claim => {
                            shown = Some(m.provider_claim_key()?);
                            m.provider_claim()?
                        }
                        Choice::Recovery(key) => m.provider_recovery(key)?,
                    };
                }
                Step::ProviderPending => return Err(NOT_YET.into()),
                Step::Ignore => {}
                _ => return Err("not a step here".into()),
            }
        }
    }
}

/// A first sign-in on an open relay: the provider's person takes a name and
/// claims. Returns the connection, what it signed in with, and the recovery key.
async fn claimed(state: &Arc<ServerState>) -> (Client, voipc_crypto::account::SignedIn, [u8; 32]) {
    let (url, code, ticket) = open_page(state).await;
    assert_eq!(browser(state, &url, &code).await, StatusCode::OK);
    let (c, signed) = sign_in(state, ticket, Choice::Claim).await.unwrap();
    let key = voipc_crypto::account::recovery_parse(signed.recovery.as_ref().unwrap()).unwrap();
    (c, signed, key)
}

fn stored_keys(blobs: &[VaultBlob]) -> Vec<&str> {
    blobs.iter().map(|b| b.k.as_str()).collect()
}

#[tokio::test]
async fn a_relay_without_providers_lists_none_and_offers_no_page() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let first = provider_ask(AccountStart::Providers, PROTOCOL_VERSION, APP_VERSION);
    let mut c = open_raw(&state, &first).await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthStep(AuthStep::Providers { ref kinds })) if kinds.is_empty()
    ),);
    let first = provider_ask(
        AccountStart::Provider {
            kind: ProviderKind::Discord,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    let mut c = open_raw(&state, &first).await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthError { .. })
    ));
}

/// Nothing is asked of the provider before the code is typed, and three wrong ones end
/// it: that is what a person sent somebody else's link does. The page never shows the
/// code, so a person who does not see one in their app has nothing to pick (rc.2 device
/// run: a careless tap among three passed one time in three through a server in between).
#[tokio::test]
async fn the_flow_waits_for_the_right_code_and_three_wrong_ones_end_it() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (url, code, ticket) = open_page(&state).await;

    let not_yet = sign_in(&state, ticket.clone(), Choice::Claim).await;
    assert_eq!(not_yet.err().as_deref(), Some(NOT_YET));
    assert!(
        !status(&state, &ticket).await,
        "asking does not end the flow"
    );

    let s = state_in(&url).to_string();
    let page = back(&state, &s, "abc");
    assert_eq!(page.status(), StatusCode::OK);
    let csp = page
        .headers()
        .get(hyper::header::CONTENT_SECURITY_POLICY)
        .unwrap();
    assert!(csp.to_str().unwrap().contains("form-action 'self'"));
    let body = page.into_body().collect().await.unwrap().to_bytes();
    let body = String::from_utf8_lossy(&body);
    assert!(!body.contains(&code), "the page shows no code: {body}");
    assert!(
        body.contains("name=\"pick\" inputmode=\"numeric\""),
        "{body}"
    );
    let key = page_key(back(&state, &s, "abc")).await;
    let not_yet = sign_in(&state, ticket.clone(), Choice::Claim).await;
    assert_eq!(
        not_yet.err().as_deref(),
        Some(NOT_YET),
        "back from the provider, nothing typed"
    );

    let wrong = if code == "100000" { "100001" } else { "100000" };
    for left in ["2 tries left", "1 try left"] {
        let typed = provider::page::confirm(
            &state,
            format!("state={s}&pick={wrong}&key={key}").as_bytes(),
            LO,
        )
        .await;
        assert_eq!(typed.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body = typed.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains(left) && !body.contains(&code), "{body}");
        assert!(!status(&state, &ticket).await, "asked again, not ended");
    }
    let third = tap(&state, &format!("state={s}&pick={wrong}&key={key}")).await;
    assert_eq!(third, StatusCode::FORBIDDEN);
    // Then the right code changes nothing
    let again = tap(&state, &format!("state={s}&pick={code}&key={key}")).await;
    assert_eq!(again, StatusCode::GONE);
    assert!(status(&state, &ticket).await, "through, if not well");
    let ended = sign_in(&state, ticket, Choice::Claim).await;
    assert!(ended.err().unwrap().contains("not the one"));
}

/// A slip, then the code with a space in it: through.
#[tokio::test]
async fn a_slip_is_typed_again() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (url, code, ticket) = open_page(&state).await;
    let s = state_in(&url).to_string();
    let key = page_key(back(&state, &s, "abc")).await;
    let wrong = if code == "100000" { "100001" } else { "100000" };
    let slip = tap(&state, &format!("state={s}&pick={wrong}&key={key}")).await;
    assert_eq!(slip, StatusCode::UNPROCESSABLE_ENTITY);
    let spaced = format!("{}+{}", &code[..3], &code[3..]);
    let typed = tap(&state, &format!("state={s}&pick={spaced}&key={key}")).await;
    assert_eq!(typed, StatusCode::OK, "{spaced}");
    let (_c, signed) = sign_in(&state, ticket, Choice::Claim).await.unwrap();
    assert!(signed.recovery.is_some());
}

/// Whoever starts a sign-in holds its `state` and its code, and can send the
/// link to somebody. That person's approval must not be theirs to use.
#[tokio::test]
async fn a_tap_from_outside_the_browser_that_came_back_does_nothing() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (url, code, ticket) = open_page(&state).await;
    let s = state_in(&url).to_string();
    let without_key = format!("state={s}&pick={code}");
    assert_eq!(tap(&state, &without_key).await, StatusCode::GONE);

    let key = page_key(back(&state, &s, "abc")).await;
    for tried in [
        without_key.clone(),
        format!("{without_key}&key="),
        format!("{without_key}&key={}", "A".repeat(43)),
        // Nor may a wrong key end the flow with a wrong pick
        format!("state={s}&pick=000&key={}", "A".repeat(43)),
    ] {
        assert_eq!(tap(&state, &tried).await, StatusCode::GONE, "{tried}");
        assert!(!status(&state, &ticket).await, "{tried}");
        let not_yet = sign_in(&state, ticket.clone(), Choice::Claim).await;
        assert_eq!(not_yet.err().as_deref(), Some(NOT_YET), "{tried}");
    }
    // A callback with no code is handed no key
    let bare = provider::page::callback(&state, "/account/oauth/discord/cb", &format!("state={s}"));
    assert_eq!(bare.status(), StatusCode::GONE);

    // The browser that came back still can, after a reload too
    let reload = back(&state, &s, "abc");
    assert_eq!(reload.status(), StatusCode::OK);
    assert_eq!(page_key(reload).await, key, "a reload keeps the key");
    let form = format!("{without_key}&key={key}");
    assert_eq!(tap(&state, &form).await, StatusCode::OK);
    assert!(status(&state, &ticket).await);
    sign_in(&state, ticket, Choice::Claim).await.unwrap();
}

#[tokio::test]
async fn a_link_is_not_tied_by_someone_else_tapping() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    *subject.lock().unwrap() = "3003".into();
    let (mut c, _, _) = register_with(&state, "wendy").await;
    password_again(&mut c, &state, "wendy").await;
    c.send(&ClientMessage::Account(AccountRequest::ProviderStart {
        kind: ProviderKind::Discord,
        link: true,
        secret: None,
        totp: None,
        recovery_code: None,
    }))
    .await;
    let ServerMessage::Account(AccountReply::ProviderBrowser { url, code }) =
        c.expect("page", |m| reply(m).is_some()).await
    else {
        panic!("no page")
    };
    // The signed-in connection's exporter, as for a sign-in's page
    assert_eq!(
        code,
        voipc_crypto::bind::provider_code(&TEST_BIND, url.as_bytes())
    );
    let s = state_in(&url).to_string();
    let page = back(&state, &s, "abc");
    assert_eq!(page.status(), StatusCode::OK);
    let outside = tap(&state, &format!("state={s}&pick={code}")).await;
    assert_eq!(outside, StatusCode::GONE);
    c.send(&ClientMessage::Account(AccountRequest::ProviderList))
        .await;
    let ServerMessage::Account(AccountReply::Providers { linked, .. }) =
        c.expect("list", |m| reply(m).is_some()).await
    else {
        panic!("no list")
    };
    assert!(linked.is_empty(), "{linked:?}");

    assert_eq!(browser(&state, &url, &code).await, StatusCode::OK);
    assert!(matches!(
        c.expect("done", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::ProviderDone { link: true, .. })
    ));
}

#[tokio::test]
async fn a_step_up_is_not_given_by_someone_else_tapping() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut c, _, _) = claimed(&state).await;
    c.send(&ClientMessage::Account(AccountRequest::ProviderStart {
        kind: ProviderKind::Discord,
        link: false,
        secret: None,
        totp: None,
        recovery_code: None,
    }))
    .await;
    let ServerMessage::Account(AccountReply::ProviderBrowser { url, code }) =
        c.expect("page", |m| reply(m).is_some()).await
    else {
        panic!("no page")
    };
    let s = state_in(&url).to_string();
    back(&state, &s, "abc");
    let outside = tap(&state, &format!("state={s}&pick={code}")).await;
    assert_eq!(outside, StatusCode::GONE);

    assert_eq!(browser(&state, &url, &code).await, StatusCode::OK);
    assert!(matches!(
        c.expect("done", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::ProviderDone { link: false, .. })
    ));
}

/// W2-19: the tap's request ends while the relay asks the provider (a closed tab, a phone
/// off its network). The exchange went with it, and the app heard "pending" until the
/// flow expired.
#[tokio::test]
async fn a_browser_gone_mid_exchange_still_finishes_the_sign_in() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    *subject.lock().unwrap() = "slow-2002".into();
    let (url, code, ticket) = open_page(&state).await;
    let s = state_in(&url).to_string();
    let came_back = back(&state, &s, "abc");
    let key = page_key(came_back).await;
    let form = format!("state={s}&pick={code}&key={key}");
    let cut = tokio::time::timeout(
        Duration::from_millis(50),
        provider::page::confirm(&state, form.as_bytes(), LO),
    )
    .await;
    assert!(cut.is_err(), "the browser left before the answer");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !status(&state, &ticket).await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the flow finished without the browser");
    sign_in(&state, ticket, Choice::Claim).await.unwrap();
}

/// The text of the page a tap gets back.
async fn tap_page(state: &Arc<ServerState>, url: &str, pick: &str) -> String {
    let s = state_in(url);
    let came_back = back(state, s, "abc");
    let key = page_key(came_back).await;
    let form = format!("state={s}&pick={pick}&key={key}");
    let page = provider::page::confirm(state, form.as_bytes(), LO).await;
    assert_eq!(page.status(), StatusCode::OK);
    let body = page.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&body).into_owned()
}

/// W2-20: a link whose app went away, or that failed, said "Done" on the page.
#[tokio::test]
async fn a_link_that_did_not_happen_does_not_say_done() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    async fn start_link(c: &mut Client, state: &Arc<ServerState>, name: &str) {
        password_again(c, state, name).await;
        c.send(&ClientMessage::Account(AccountRequest::ProviderStart {
            kind: ProviderKind::Discord,
            link: true,
            secret: None,
            totp: None,
            recovery_code: None,
        }))
        .await;
    }
    // The Discord account is someone else's already
    let (_xan, xi) = register(&state, "xan").await;
    link_directly(&state, AccountId(xi.id), "3003").await;
    *subject.lock().unwrap() = "3003".into();
    let (mut c, _, _) = register_with(&state, "wendy").await;
    start_link(&mut c, &state, "wendy").await;
    let ServerMessage::Account(AccountReply::ProviderBrowser { url, code }) =
        c.expect("page", |m| reply(m).is_some()).await
    else {
        panic!("no page")
    };
    let page = tap_page(&state, &url, &code).await;
    assert!(page.contains("did not work"), "{page}");
    assert!(!page.contains("go back to the app"), "{page}");
    assert!(matches!(
        c.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));

    // The app went away while the browser was up
    *subject.lock().unwrap() = "3004".into();
    start_link(&mut c, &state, "wendy").await;
    let ServerMessage::Account(AccountReply::ProviderBrowser { url, code }) =
        c.expect("page", |m| reply(m).is_some()).await
    else {
        panic!("no page")
    };
    let before = state.sessions.len();
    drop(c);
    tokio::time::timeout(HANG, async {
        while state.sessions.len() >= before {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let page = tap_page(&state, &url, &code).await;
    assert!(page.contains(provider::page::APP_GONE), "{page}");

    // The control: one that happens says so
    let (mut c, _, _) = register_with(&state, "yuri").await;
    start_link(&mut c, &state, "yuri").await;
    let ServerMessage::Account(AccountReply::ProviderBrowser { url, code }) =
        c.expect("page", |m| reply(m).is_some()).await
    else {
        panic!("no page")
    };
    let page = tap_page(&state, &url, &code).await;
    assert!(page.contains("go back to the app"), "{page}");
    assert!(matches!(
        c.expect("done", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::ProviderDone { link: true, .. })
    ));
}

/// The key goes with one provider code. Holding `state` gets someone a key to
/// a code they brought themselves, never a key to somebody else's.
#[tokio::test]
async fn another_code_back_takes_the_flow_and_the_key_with_it() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (url, code, ticket) = open_page(&state).await;
    let s = state_in(&url).to_string();
    let junk = page_key(back(&state, &s, "junk")).await;
    let real = page_key(back(&state, &s, "abc")).await;
    assert!(!junk.is_empty() && !real.is_empty());
    assert_ne!(junk, real);
    let stale = format!("state={s}&pick={code}&key={junk}");
    assert_eq!(tap(&state, &stale).await, StatusCode::GONE);
    assert!(!status(&state, &ticket).await);
    let fresh = format!("state={s}&pick={code}&key={real}");
    assert_eq!(tap(&state, &fresh).await, StatusCode::OK);
    assert!(status(&state, &ticket).await);
}

/// A person who did not start this, or changed their mind, cancels: it ends, and says it
/// was cancelled, not that a code was wrong. One field, no codes to pick from.
#[tokio::test]
async fn cancel_ends_the_sign_in() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (url, code, ticket) = open_page(&state).await;
    let s = state_in(&url).to_string();
    let page = back(&state, &s, "abc");
    let body = page.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("name=\"none\""), "{html}");
    assert_eq!(html.matches("name=\"pick\"").count(), 1, "{html}");

    let key = page_key(back(&state, &s, "abc")).await;
    let none = format!("state={s}&key={key}&none=1");
    assert_eq!(tap(&state, &none).await, StatusCode::OK);
    let late = format!("state={s}&pick={code}&key={key}");
    assert_eq!(tap(&state, &late).await, StatusCode::GONE);
    assert!(status(&state, &ticket).await);
    let ended = sign_in(&state, ticket, Choice::Claim).await;
    assert_eq!(
        ended.err().as_deref(),
        Some("Cancelled on the sign-in page.")
    );
}

/// Each /64 of one /48, inside its own limit, is what held every sign-in out.
#[tokio::test]
async fn a_stranger_with_one_site_cannot_keep_everyone_out() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let mut started = 0;
    for subnet in 0..410 {
        let ip = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, subnet, 0, 0, 0, 1));
        for _ in 0..10 {
            started += usize::from(open_page_from(&state, ip).await.is_ok());
        }
    }
    assert!(started < 100, "{started} started from one /48");
    let elsewhere = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 2, 0, 0, 0, 0, 1));
    open_page_from(&state, elsewhere).await.unwrap();
}

/// The same one level up: a leased /32 holds 65 536 /48s, each with a whole
/// budget of its own.
#[tokio::test]
async fn a_stranger_with_a_whole_block_cannot_keep_everyone_out() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let began = Instant::now();
    let mut started = 0;
    for site in 0..4096 {
        let ip = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, site, 0, 0, 0, 0, 1));
        started += usize::from(open_page_from(&state, ip).await.is_ok());
    }
    let most = 257.0 + began.elapsed().as_secs_f64();
    assert!((started as f64) <= most, "{started} started from one /32");
    let elsewhere = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb9, 0, 0, 0, 0, 0, 1));
    open_page_from(&state, elsewhere).await.unwrap();
}

/// Enough IPv4 addresses fill the table whatever each one's limit: nobody is
/// refused for it, and it costs whoever holds the most, not someone holding one.
#[tokio::test]
async fn a_full_table_drops_from_whoever_holds_the_most_and_refuses_nobody() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let host = |h: u32| IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + h));
    let (lone, _, lone_ticket) = open_page_from(&state, host(5000)).await.unwrap();
    let mut flood = Vec::new();
    for address in 0..410 {
        for _ in 0..10 {
            flood.push(open_page_from(&state, host(address)).await.unwrap());
        }
    }
    open_page_from(&state, host(5001)).await.unwrap();

    let (first, _, first_ticket) = &flood[0];
    assert_eq!(
        back(&state, state_in(first), "abc").status(),
        StatusCode::GONE
    );
    let asked = provider_ask(
        AccountStart::ProviderStatus {
            ticket: first_ticket.clone(),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    let Some(ServerMessage::AuthError { reason }) = open_raw(&state, &asked).await.next().await
    else {
        panic!("a dropped flow is not still going")
    };
    assert!(reason.contains("has ended"), "{reason}");

    let (newest, _, _) = flood.last().unwrap();
    assert_eq!(
        back(&state, state_in(newest), "abc").status(),
        StatusCode::OK,
        "only the oldest went"
    );
    assert_eq!(
        back(&state, state_in(&lone), "abc").status(),
        StatusCode::OK,
        "someone holding one is safe"
    );
    assert!(!status(&state, &lone_ticket).await);
}

/// A shared IPv4 prefix is as often a carrier's NAT as one site, so no budget
/// above the address reaches it.
#[tokio::test]
async fn one_ipv4_address_is_not_a_site() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    for host in 1..=200 {
        let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, host));
        open_page_from(&state, ip).await.unwrap();
    }
    let one = Ipv4Addr::new(203, 0, 113, 7);
    for _ in 0..10 {
        open_page_from(&state, IpAddr::V4(one)).await.unwrap();
    }
    for over in [IpAddr::V4(one), IpAddr::V6(one.to_ipv6_mapped())] {
        let refused = open_page_from(&state, over).await.unwrap_err();
        assert!(refused.contains("Too many sign-ins"), "{over}: {refused}");
    }
    let next = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 8));
    open_page_from(&state, next).await.unwrap();
}

#[tokio::test]
async fn a_callback_for_no_flow_or_another_provider_ends_there() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let gone = provider::page::callback(
        &state,
        "/account/oauth/discord/cb",
        "state=nothing&code=abc",
    );
    assert_eq!(gone.status(), StatusCode::GONE);
    let (url, _, _) = open_page(&state).await;
    let other = provider::page::callback(
        &state,
        "/account/oauth/google/cb",
        &format!("state={}&code=abc", state_in(&url)),
    );
    assert_eq!(other.status(), StatusCode::GONE);
}

#[tokio::test]
async fn the_first_sign_in_claims_with_a_recovery_key_and_no_password_slot() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_c, signed, _) = claimed(&state).await;
    assert_eq!(signed.name, "deedee");
    let relay = relay_of(&state);
    let user = relay
        .store()
        .user_by_username("deedee")
        .await
        .unwrap()
        .unwrap();
    assert!(!user.has_password);
    let stored = relay.vault(user.id).await.unwrap();
    let keys = stored_keys(&stored);
    assert!(!keys.contains(&"slot.pass"), "{keys:?}");
    assert!(
        keys.contains(&"slot.recovery") && keys.contains(&"slot.reset"),
        "{keys:?}"
    );
    assert_eq!(
        relay.identity(user.id).await.unwrap().unwrap(),
        signed.identity.public_key().serialize().to_vec()
    );
}

/// The recovery key opens the same vault on a new device, the same identity
/// comes out, and the live connection is taken over only then.
#[tokio::test]
async fn a_new_device_comes_in_with_the_recovery_key() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (old, signed, key) = claimed(&state).await;
    let (url, code, ticket) = open_page(&state).await;
    browser(&state, &url, &code).await;
    let (_c, again) = sign_in(&state, ticket, Choice::Recovery(key))
        .await
        .unwrap();
    assert_eq!(
        again.identity.public_key().serialize(),
        signed.identity.public_key().serialize()
    );
    assert!(again.recovery.is_none(), "shown once, at the claim");
    let mut old = old;
    loop {
        match old.next().await {
            Some(ServerMessage::Disconnected { reason }) => {
                assert!(reason.contains("another device"), "{reason}");
                break;
            }
            Some(_) => {}
            None => panic!("closed without saying why"),
        }
    }
}

/// Steps to `ProviderSigned` for an account that exists, by hand.
async fn at_the_choice(state: &Arc<ServerState>) -> (Client, Vec<u8>, Vec<VaultBlob>, bool) {
    let (url, code, ticket) = open_page(state).await;
    browser(state, &url, &code).await;
    let first = ClientMessage::Authenticate {
        username: String::new(),
        protocol_version: PROTOCOL_VERSION,
        app_version: APP_VERSION.to_string(),
        identity_key: None,
        prekey_bundle: None,
        account: Some(AccountStart::ProviderResume { ticket }),
    };
    let mut c = open_raw(state, &first).await;
    let Some(ServerMessage::AuthStep(AuthStep::ProviderSigned {
        challenge,
        blobs,
        claim,
        ..
    })) = c.next().await
    else {
        panic!("no ProviderSigned")
    };
    (c, challenge, blobs, claim)
}

/// The hole this all exists for: `Keys` only compares a public key, which a
/// relay's members can all see. Without the vault, nobody gets to it, and the
/// real person's connection is not touched.
#[tokio::test]
async fn a_hijacked_provider_account_gets_no_admission_and_takes_nothing_over() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut real, signed, _) = claimed(&state).await;
    let public = signed.identity.public_key().serialize().to_vec();

    let (mut c, _, _, claim) = at_the_choice(&state).await;
    assert!(!claim);
    c.send(&keys(&public, false)).await;
    assert!(
        matches!(c.next().await, Some(ServerMessage::AuthError { .. })),
        "the public key alone is no way in"
    );

    let (mut c, _, _, _) = at_the_choice(&state).await;
    c.send(&ClientMessage::AuthContinue(
        AuthContinue::ProviderProofBound {
            signature: vec![0; 64],
            web: false,
        },
    ))
    .await;
    let Some(ServerMessage::AuthError { reason }) = c.next().await else {
        panic!("a made-up signature is no way in")
    };
    assert!(reason.contains("does not open"), "{reason}");

    // And someone else's real signature, over the right challenge
    let (mut c, challenge, _, _) = at_the_choice(&state).await;
    let stranger = voipc_crypto::generate_identity_key_pair();
    let relay_id = relay_of(&state).relay_id;
    let sign = |id, challenge: &[u8], b: Binding| {
        ClientMessage::AuthContinue(AuthContinue::ProviderProofBound {
            signature: voipc_crypto::account::provider_proof_bound(
                id, &relay_id, "deedee", challenge, &b,
            ),
            web: b.web(),
        })
    };
    c.send(&sign(&stranger, &challenge, Binding::Tls(TEST_BIND)))
        .await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthError { .. })
    ));

    // W1-24: the person's own proof, as a server between their app and this relay
    // holds it: bound to that server's connection, or in the unbound shape
    let (mut c, challenge, _, _) = at_the_choice(&state).await;
    c.send(&sign(
        &signed.identity,
        &challenge,
        Binding::Tls([0x77; 32]),
    ))
    .await;
    let Some(ServerMessage::AuthError { reason }) = c.next().await else {
        panic!("a proof for another connection opened it")
    };
    assert!(reason.contains("not made on this connection"), "{reason}");
    let (mut c, challenge, _, _) = at_the_choice(&state).await;
    c.send(&ClientMessage::AuthContinue(AuthContinue::ProviderProof {
        signature: voipc_crypto::account::provider_proof(
            &signed.identity,
            &relay_id,
            "deedee",
            &challenge,
        ),
    }))
    .await;
    assert!(
        matches!(c.next().await, Some(ServerMessage::AuthError { .. })),
        "the unbound shape opened it"
    );

    real.send(&ClientMessage::Ping { timestamp: 7 }).await;
    real.expect("the real connection lives on", |m| {
        matches!(m, ServerMessage::Pong { timestamp: 7 })
    })
    .await;

    // The control: the same proof, bound to this connection, opens it
    let (mut c, challenge, _, _) = at_the_choice(&state).await;
    c.send(&sign(&signed.identity, &challenge, Binding::Tls(TEST_BIND)))
        .await;
    c.send(&keys(&public, false)).await;
    c.expect("signed in", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;
}

#[tokio::test]
async fn the_password_slot_never_goes_out_to_a_provider_sign_in() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (_c, _, _) = register_with(&state, "wendy").await;
    let relay = relay_of(&state);
    let wendy = relay
        .store()
        .user_by_username("wendy")
        .await
        .unwrap()
        .unwrap();
    assert!(
        relay
            .vault(wendy.id)
            .await
            .unwrap()
            .iter()
            .any(|b| b.k == "slot.pass"),
        "the control: this vault has one"
    );
    *subject.lock().unwrap() = "2002".into();
    link_directly(&state, wendy.id, "2002").await;

    let (url, code, ticket) = open_page(&state).await;
    browser(&state, &url, &code).await;
    let first = provider_ask(
        AccountStart::ProviderResume { ticket },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    let mut c = open_raw(&state, &first).await;
    let Some(ServerMessage::AuthStep(AuthStep::ProviderSigned {
        name,
        has_password,
        claim,
        blobs,
        ..
    })) = c.next().await
    else {
        panic!("no ProviderSigned")
    };
    assert_eq!(name, "wendy");
    assert!(has_password && !claim);
    assert!(
        !stored_keys(&blobs).contains(&"slot.pass"),
        "{:?}",
        stored_keys(&blobs)
    );
}

/// An identity on record for `user`'s account: what a provider's `credential`
/// row looks like when made by hand, with fields l4f's `Credential` keeps public.
async fn link_directly(state: &Arc<ServerState>, user: AccountId, subject: &str) {
    let c = l4f_accounts::model::Credential {
        kind: Kind::Discord.credential_kind(),
        ext_id: subject.as_bytes().to_vec(),
        user_id: user,
        public_key: None,
        alg: 0,
        sign_count: 0,
        flags: 0,
        name: "dee_d".into(),
        created_at: l4f_accounts::util::now(),
        last_used_at: None,
        public: false,
    };
    assert!(relay_of(state).store().insert_credential(&c).await.unwrap());
}

/// A code makes the session fresh, and fresh is what a password's reset asks.
/// Here it must not matter: the code says nothing about the vault.
#[tokio::test]
async fn a_provider_and_a_code_cannot_replace_an_identity() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut c, signed, key) = claimed(&state).await;
    let secret = totp_on(&mut c).await;
    drop(c);

    let (url, code, ticket) = open_page(&state).await;
    browser(&state, &url, &code).await;
    let first = provider_ask(
        AccountStart::ProviderResume { ticket },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    let mut c = open_raw(&state, &first).await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthStep(AuthStep::NeedTotp))
    ));
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30 + 1)
    );
    c.send(&ClientMessage::AuthContinue(AuthContinue::Totp { code }))
        .await;
    let msg = c.next().await.unwrap();
    let (mut m, _) = SignIn::start(
        "",
        Method::Provider {
            ticket: vec![],
            invite: None,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    m.on_message(&msg).unwrap();
    // The vault opened and proved, as the real person's device would
    let Step::Send(proof) = m.provider_recovery(&key).unwrap().remove(0) else {
        panic!("no proof")
    };
    c.send(&proof).await;
    c.send(&keys(&IDENTITY_OTHER, true)).await;
    let Some(ServerMessage::AuthError { reason }) = c.next().await else {
        panic!("an identity replaced through a provider")
    };
    assert!(reason.contains("not your account's"), "{reason}");
    let on_record = relay_of(&state)
        .identity(
            relay_of(&state)
                .store()
                .user_by_username("deedee")
                .await
                .unwrap()
                .unwrap()
                .id,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(on_record, signed.identity.public_key().serialize().to_vec());
}

/// A claim is for an account nobody opened, and a relay's answer is not
/// what makes that so: the database's identity row is.
#[tokio::test]
async fn a_claim_is_refused_once_an_identity_exists() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_real, signed, _) = claimed(&state).await;
    let (mut c, _, _, _) = at_the_choice(&state).await;
    c.send(&ClientMessage::AuthContinue(AuthContinue::Claim {
        identity_key: IDENTITY_OTHER.to_vec(),
        vault: vec![reset_slot()],
    }))
    .await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthError { .. })
    ));
    let relay = relay_of(&state);
    let user = relay
        .store()
        .user_by_username("deedee")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        relay.identity(user.id).await.unwrap().unwrap(),
        signed.identity.public_key().serialize().to_vec()
    );
    assert!(
        relay
            .vault(user.id)
            .await
            .unwrap()
            .iter()
            .any(|b| b.k == "slot.recovery"),
        "the vault is still there"
    );
}

/// Two devices at the same unopened account: the database decides, not what
/// the relay told each of them a moment ago.
#[tokio::test]
async fn the_second_of_two_claims_changes_nothing() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_c, signed, _) = claimed(&state).await;
    let relay = relay_of(&state);
    let user = relay
        .store()
        .user_by_username("deedee")
        .await
        .unwrap()
        .unwrap();
    let before = relay.vault(user.id).await.unwrap();
    let err = provider::back::claim(
        relay,
        user.id,
        &user.username,
        &IDENTITY_OTHER,
        &[reset_slot()],
    )
    .await
    .unwrap_err();
    assert!(err.contains("opened just now"), "{err}");
    assert_eq!(
        relay.identity(user.id).await.unwrap().unwrap(),
        signed.identity.public_key().serialize().to_vec()
    );
    assert_eq!(relay.vault(user.id).await.unwrap().len(), before.len());
}

/// A claim that died halfway left blobs nobody can open, and no identity.
#[tokio::test]
async fn a_claim_goes_through_what_a_dead_one_left() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_c, _) = register(&state, "gwen").await;
    let relay = relay_of(&state);
    let user = relay
        .store()
        .user_by_username("gwen")
        .await
        .unwrap()
        .unwrap();
    db_forget_identity(relay, user.id).await;
    provider::back::claim(
        relay,
        user.id,
        &user.username,
        &IDENTITY_OTHER,
        &[reset_slot()],
    )
    .await
    .unwrap();
    let keys: Vec<String> = relay
        .vault(user.id)
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.k)
        .collect();
    assert_eq!(keys, ["slot.reset"], "only what this claim wrote");
}

async fn db_forget_identity(relay: &crate::accounts::Relay, user: AccountId) {
    let l4f_accounts::store::Store::Lite(b) = relay.store() else {
        panic!("these tests run on SQLite")
    };
    sqlx::query("DELETE FROM voipc_identity WHERE account = $1")
        .bind(&user.0[..])
        .execute(&b.0)
        .await
        .unwrap();
}

/// Whoever held the old log key is out at each writer's next post: the row stays to
/// say so, though the seat and the key are gone and the new owner may be seated by then.
#[tokio::test]
async fn a_reclaimed_account_is_marked_in_every_writers_rows() {
    let (state, _db, _subject) = relay(RegistrationMode::Open).await;
    let (c, _, _) = claimed(&state).await;
    drop(c);
    let (_w, wendy, _) = register_with(&state, "wendy").await;
    let relay = relay_of(&state);
    let user = relay
        .store()
        .user_by_username("deedee")
        .await
        .unwrap()
        .unwrap();
    let writer = crate::accounts::raw(
        relay,
        &format!(
            "INSERT INTO voipc_writers (conv, owner) VALUES ('c:aa', x'{}') RETURNING id",
            hex::encode(wendy.id)
        ),
    )
    .await
    .unwrap();
    crate::accounts::raw(
        relay,
        &format!(
            "INSERT INTO voipc_seats (writer, recipient, bucket, version, wrapped) VALUES ({writer}, x'{}', 7, 0, x'00')",
            hex::encode(user.id.0)
        ),
    )
    .await
    .unwrap();
    relay.reclaim(&relay.ctx(LO, "test"), &user).await.unwrap();
    assert_eq!(
        crate::accounts::raw(relay, "SELECT COUNT(*) FROM voipc_seats WHERE dead = TRUE")
            .await
            .unwrap(),
        1
    );
}

/// The way back for someone who lost everything, from the shell only, and not
/// for an account with a password, which it would lock out.
#[tokio::test]
async fn reclaim_reopens_an_account_without_a_password_only() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (c, signed, _) = claimed(&state).await;
    drop(c);
    let relay = relay_of(&state);
    let ctx = relay.ctx(LO, "test");
    let user = relay
        .store()
        .user_by_username("deedee")
        .await
        .unwrap()
        .unwrap();
    relay.reclaim(&ctx, &user).await.unwrap();
    assert!(relay.identity(user.id).await.unwrap().is_none());
    assert!(relay.vault(user.id).await.unwrap().is_empty());

    // The same provider opens it anew, under the same name, with a new identity
    let (url, code, ticket) = open_page(&state).await;
    browser(&state, &url, &code).await;
    let (_c, again) = sign_in(&state, ticket, Choice::Claim).await.unwrap();
    assert_eq!(again.name, "deedee");
    assert_ne!(
        again.identity.public_key().serialize(),
        signed.identity.public_key().serialize()
    );

    *subject.lock().unwrap() = "5005".into();
    let (_w, _, _) = register_with(&state, "wendy").await;
    let wendy = relay
        .store()
        .user_by_username("wendy")
        .await
        .unwrap()
        .unwrap();
    let err = relay.reclaim(&ctx, &wendy).await.unwrap_err();
    assert!(err.contains("has a password"), "{err}");
    assert!(relay.identity(wendy.id).await.unwrap().is_some());
}

/// DEV-6: a friend's stored DMs went on under the key given to the account before it was
/// reclaimed. Whoever has it now opened none of them, with nothing to say so.
#[tokio::test]
async fn a_reclaimed_account_reads_what_a_friend_writes_from_then_on() {
    a_friend_writes_after_a_reclaim(true).await;
}

#[tokio::test]
async fn a_reclaimed_account_reads_what_a_friend_who_never_left_writes() {
    a_friend_writes_after_a_reclaim(false).await;
}

async fn a_friend_writes_after_a_reclaim(comes_back: bool) {
    use voipc_crypto::sync::{AccountSync, Event, Prefs};
    let read = |events: &[Event]| -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Message { envelope, .. } => {
                    Some(voipc_crypto::envelope::open_envelope(envelope).text)
                }
                _ => None,
            })
            .collect()
    };
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let sync = |signed: &voipc_crypto::account::SignedIn, id| {
        let (mut s, first) = AccountSync::start(signed, id, Default::default(), true);
        s.set_protocol(PROTOCOL_VERSION);
        (s, first)
    };
    let (mut dee, signed, _) = claimed(&state).await;
    let user = relay_of(&state)
        .store()
        .user_by_username("deedee")
        .await
        .unwrap()
        .unwrap();
    let id = user.id.0;
    let (mut hers, first) = sync(&signed, id);
    pump(&mut dee, &mut hers, first).await;
    drop(dee);
    let (mut fred, f, fred_signed) = register_with(&state, "fred").await;
    let (mut his, first) = sync(&fred_signed, f.id);
    pump(&mut fred, &mut his, first).await;
    let save = his.set_prefs(Prefs {
        cloud: true,
        asked: true,
    });
    pump(&mut fred, &mut his, save).await;
    let dm = |id: &str, text: &str| voipc_crypto::envelope::envelope(id, text, None);
    let out = his.send_dm(id, dm("m1", "before"), 1_700_000_000_000, None);
    pump(&mut fred, &mut his, out).await;

    // She lost everything, the server's shell gives the account back, and she opens it anew
    let relay = relay_of(&state);
    relay.reclaim(&relay.ctx(LO, "test"), &user).await.unwrap();
    let (mut dee, signed, recovery) = claimed(&state).await;
    let (mut hers, first) = sync(&signed, id);
    pump(&mut dee, &mut hers, first).await;
    drop(dee);

    // Fred writes: his app knows the key it used last, from the vault if he comes back, or, where
    // he was here all along, from this connection
    if comes_back {
        drop(fred);
        let (c, _, fred_signed) = sign_in_password(&state, "fred").await;
        let (sync, first) = sync(&fred_signed, f.id);
        (fred, his) = (c, sync);
        assert_eq!(read(&pump(&mut fred, &mut his, first).await), ["before"]);
    }
    let out = his.send_dm(id, dm("m2", "after"), 1_700_000_001_000, None);
    let events = pump(&mut fred, &mut his, out).await;
    let kept = events.iter().any(|e| matches!(e, Event::Kept { .. }));
    assert!(kept, "{events:?}");
    drop(fred);

    let (url, code, ticket) = open_page(&state).await;
    browser(&state, &url, &code).await;
    let (mut dee, signed) = sign_in(&state, ticket, Choice::Recovery(recovery))
        .await
        .unwrap();
    let (mut hers, first) = sync(&signed, id);
    assert_eq!(read(&pump(&mut dee, &mut hers, first).await), ["after"]);

    // He still opens both on a new device
    let (mut fred, _, fred_signed) = sign_in_password(&state, "fred").await;
    let (mut his, first) = sync(&fred_signed, f.id);
    let both = read(&pump(&mut fred, &mut his, first).await);
    assert_eq!(both, ["before", "after"]);
}

/// How an account without a password gets one: the recovery key, as anyone
/// who forgot theirs. It then signs in with it, from any device.
#[tokio::test]
async fn the_recovery_key_adds_a_password_to_an_account_without_one() {
    use voipc_crypto::account::recovery_text;
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (c, signed, key) = claimed(&state).await;
    drop(c);
    tokio::time::sleep(Duration::from_millis(100)).await;
    reset_with(
        &state,
        "deedee",
        &recovery_text(&key),
        "a brand new password",
        None,
    )
    .await
    .unwrap();
    let relay = relay_of(&state);
    let user = relay
        .store()
        .user_by_username("deedee")
        .await
        .unwrap()
        .unwrap();
    assert!(user.has_password);

    let (mut m, first) = SignIn::start(
        "deedee",
        Method::Password {
            password: zeroize::Zeroizing::new("a brand new password".into()),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(&state, &first).await;
    drive(&mut c, &mut m).await.unwrap();
    assert_eq!(
        m.finish().unwrap().identity.public_key().serialize(),
        signed.identity.public_key().serialize()
    );
}

/// A claim needs what every account's reset depends on.
#[tokio::test]
async fn a_claim_without_a_reset_key_is_refused() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (url, code, ticket) = open_page(&state).await;
    browser(&state, &url, &code).await;
    let first = provider_ask(
        AccountStart::ProviderResume { ticket },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    let (mut m, _) = SignIn::start(
        "",
        Method::Provider {
            ticket: vec![],
            invite: None,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(&state, &first).await;
    let msg = c.next().await.unwrap();
    for s in m.on_message(&msg).unwrap() {
        assert!(matches!(s, Step::ProviderSignup { .. }));
    }
    c.send(&m.provider_signup("deedee").unwrap()).await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthStep(AuthStep::ProviderSigned {
            claim: true,
            ..
        }))
    ));
    c.send(&ClientMessage::AuthContinue(AuthContinue::Claim {
        identity_key: IDENTITY_OTHER.to_vec(),
        vault: vec![],
    }))
    .await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthError { .. })
    ));
    let relay = relay_of(&state);
    let user = relay
        .store()
        .user_by_username("deedee")
        .await
        .unwrap()
        .unwrap();
    assert!(
        relay.identity(user.id).await.unwrap().is_none(),
        "still unclaimed"
    );
}

/// A link's maker, on any relay: someone with an account, made from the shell.
async fn link_maker(state: &Arc<ServerState>) -> AccountId {
    let relay = state.accounts.clone().unwrap();
    let ctx = relay.ctx(LO, "test");
    let name = format!("maker{:04}", rand::random::<u16>());
    let code = relay
        .accounts
        .invite_create_as_host(&ctx, Some(&name), 1)
        .await
        .unwrap();
    let form = l4f_accounts::service::InviteForm {
        code: &code,
        username: &name,
        password: "a long enough password here",
        email: None,
        display_name: None,
    };
    relay
        .accounts
        .register_invite(&ctx, form)
        .await
        .unwrap()
        .info
        .user_id
}

async fn in_group(state: &ServerState, name: &str, group: &str) -> bool {
    let relay = state.accounts.as_ref().unwrap();
    let user = relay.store().user_by_username(name).await.unwrap().unwrap();
    relay
        .store()
        .user_roles(user.id)
        .await
        .unwrap()
        .iter()
        .any(|r| r.name == group)
}

/// Where sign-up is by invite: a link lets a stranger in through a provider, as
/// it does with a password, with its limits and its starting group.
#[tokio::test]
async fn a_link_lets_a_stranger_in_through_a_provider() {
    let (state, _db, subject) = relay(RegistrationMode::Invite).await;
    group(&state, "crew", Some("Crew"), &[]).await;
    let relay = state.accounts.clone().unwrap();
    let maker = link_maker(&state).await;
    let (code, _) = relay
        .link_new(1, 7, Some("crew"), maker)
        .await
        .unwrap()
        .unwrap();

    // A name that is taken asks again, and costs no use
    let (url, shown, ticket) = open_page(&state).await;
    browser(&state, &url, &shown).await;
    let taken = relay
        .store()
        .user_by_id(maker)
        .await
        .unwrap()
        .unwrap()
        .username;
    sign_in_with(
        &state,
        ticket,
        Some(&code),
        Choice::Claim,
        &[&taken, "deedee"],
    )
    .await
    .expect("signed up under the second name");
    assert!(
        in_group(&state, "deedee", "crew").await,
        "its starting group"
    );
    assert_eq!(relay.links().await.unwrap()[0].uses, 1);
    let dee = relay
        .store()
        .user_by_username("deedee")
        .await
        .unwrap()
        .unwrap();
    let audit = relay.store().audit_of(dee.id, 50).await.unwrap();
    let used = audit
        .iter()
        .find(|e| e.event == "invite_link_used")
        .unwrap();
    assert_eq!(used.actor_id, Some(maker), "by whose link");

    // Used up: nobody else gets in on it
    *subject.lock().unwrap() = "someone-else".into();
    let (url, shown, ticket) = open_page(&state).await;
    browser(&state, &url, &shown).await;
    let err = sign_in_with(&state, ticket, Some(&code), Choice::Claim, &["other"])
        .await
        .err()
        .unwrap();
    assert!(err.contains("not valid"), "{err}");
}

/// An admin's single-use code works through a provider too, and is spent.
#[tokio::test]
async fn an_invite_code_lets_a_stranger_in_through_a_provider() {
    let (state, _db, subject) = relay(RegistrationMode::Invite).await;
    let relay = state.accounts.clone().unwrap();
    let ctx = relay.ctx(LO, "test");
    let code = relay
        .accounts
        .invite_create_as_host(&ctx, None, 1)
        .await
        .unwrap();
    let (url, shown, ticket) = open_page(&state).await;
    browser(&state, &url, &shown).await;
    sign_in_with(&state, ticket, Some(&code), Choice::Claim, &["deedee"])
        .await
        .expect("signed up");
    *subject.lock().unwrap() = "someone-else".into();
    let (url, shown, ticket) = open_page(&state).await;
    browser(&state, &url, &shown).await;
    let err = sign_in_with(&state, ticket, Some(&code), Choice::Claim, &["other"])
        .await
        .err();
    assert!(err.is_some(), "spent");
}

/// Where anyone may sign up, a link adds its group; one that ran out only does not.
#[tokio::test]
async fn on_an_open_relay_a_dead_link_turns_nobody_away() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    group(&state, "crew", Some("Crew"), &[]).await;
    let relay = state.accounts.clone().unwrap();
    let maker = link_maker(&state).await;
    let (code, _) = relay
        .link_new(1, 7, Some("crew"), maker)
        .await
        .unwrap()
        .unwrap();
    let (url, shown, ticket) = open_page(&state).await;
    browser(&state, &url, &shown).await;
    sign_in_with(&state, ticket, Some(&code), Choice::Claim, &["deedee"])
        .await
        .expect("signed up");
    assert!(in_group(&state, "deedee", "crew").await);

    *subject.lock().unwrap() = "someone-else".into();
    let (url, shown, ticket) = open_page(&state).await;
    browser(&state, &url, &shown).await;
    sign_in_with(&state, ticket, Some(&code), Choice::Claim, &["other"])
        .await
        .expect("anyone may sign up here");
    assert!(
        !in_group(&state, "other", "crew").await,
        "the link had run out"
    );
}

/// Sign-up closed means closed: a link is no way round it.
#[tokio::test]
async fn a_closed_relay_takes_no_link_from_a_provider_either() {
    let (state, _db, _) = relay(RegistrationMode::Closed).await;
    let relay = state.accounts.clone().unwrap();
    let maker = link_maker(&state).await;
    let (code, _) = relay.link_new(5, 7, None, maker).await.unwrap().unwrap();
    let (url, shown, ticket) = open_page(&state).await;
    browser(&state, &url, &shown).await;
    let err = sign_in_with(&state, ticket, Some(&code), Choice::Claim, &["deedee"])
        .await
        .err()
        .unwrap();
    assert!(err.contains("not valid"), "{err}");
    assert!(!relay.is_account_name("deedee").await.unwrap());
}

/// On a relay that takes invites only, a provider nobody knows makes no account.
#[tokio::test]
async fn a_closed_relay_makes_no_account_for_a_stranger() {
    let (state, _db, _) = relay(RegistrationMode::Invite).await;
    let (url, code, ticket) = open_page(&state).await;
    browser(&state, &url, &code).await;
    let err = sign_in(&state, ticket, Choice::Claim).await.err().unwrap();
    assert!(err.contains("No account here uses that sign-in"), "{err}");
}

/// A proven connection may remember its device; a remembered device's own
/// connection may not reset anything or get that for free.
#[tokio::test]
async fn only_a_proven_connection_counts_as_recent_for_remembering_a_device() {
    use voipc_crypto::account::DeviceEnrol;
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut c, signed, _) = claimed(&state).await;
    let (enrol, ask) = DeviceEnrol::start(signed.relay_id);
    c.send(&ask).await;
    let ServerMessage::Account(r) = c.expect("challenge", |m| reply(m).is_some()).await else {
        unreachable!()
    };
    assert!(matches!(r, AccountReply::DeviceChallenge { .. }), "{r:?}");
    c.send(&enrol.on_reply(&r).unwrap()).await;
    assert!(matches!(
        c.expect("added", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::DeviceAdded)
    ));
    drop(c);

    // Signed in by that device key: as a stolen device would be
    let (mut m, first) = SignIn::start(
        "deedee",
        Method::Device {
            key: enrol.key,
            relay_id: signed.relay_id,
            dek: signed.vault.dek(),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(&state, &first).await;
    drive(&mut c, &mut m).await.unwrap();
    c.send(&ClientMessage::Account(AccountRequest::DeviceChallenge))
        .await;
    let ServerMessage::Account(AccountReply::Error { request, .. }) =
        c.expect("refused", |m| reply(m).is_some()).await
    else {
        panic!("a remembered device enrolled another")
    };
    assert_eq!(request, "DeviceChallenge");
    c.send(&ClientMessage::Account(AccountRequest::DeleteAccount {
        secret: vec![],
        totp: None,
        recovery_code: None,
    }))
    .await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        c.expect("refused", |m| reply(m).is_some()).await
    else {
        panic!("a stolen device deleted the account")
    };
    assert!(reason.contains("provider"), "{reason}");
}

// ── Pairing ──

/// The old device hears the ask.
async fn pair_heard(old: &mut Client) -> (u64, Vec<u8>) {
    let ServerMessage::Account(AccountReply::PairAsked { pair, commitment }) = old
        .expect("asked", |m| {
            matches!(reply(m), Some(AccountReply::PairAsked { .. }))
        })
        .await
    else {
        unreachable!()
    };
    (pair, commitment)
}

/// The old device hears the ask and, on the person's yes, answers with its key.
async fn pair_asked(old: &mut Client) -> (u64, Vec<u8>, voipc_crypto::pair::KeyPair, Vec<u8>) {
    let (pair, commitment) = pair_heard(old).await;
    let (own, nonce) = voipc_crypto::pair::answer_key();
    old.send(&ClientMessage::Account(AccountRequest::PairNonce {
        pair,
        nonce: nonce.clone(),
    }))
    .await;
    (pair, commitment, own, nonce)
}

/// The new device takes the answer: the reveal goes out, its code comes back.
async fn pair_reveal(m: &mut SignIn, c: &mut Client) -> String {
    let msg = c.next().await.unwrap();
    let mut steps = m.on_message(&msg).unwrap();
    let Step::Send(reveal) = steps.remove(0) else {
        panic!("no reveal")
    };
    c.send(&reveal).await;
    let Step::PairCode { code } = steps.remove(0) else {
        panic!("no code")
    };
    code
}

/// The old device checks the reveal and works out its own code.
async fn pair_revealed(old: &mut Client, commitment: &[u8], nonce: &[u8]) -> (Vec<u8>, String) {
    let ServerMessage::Account(AccountReply::PairRevealed {
        ephemeral, blind, ..
    }) = old
        .expect("revealed", |m| {
            matches!(reply(m), Some(AccountReply::PairRevealed { .. }))
        })
        .await
    else {
        unreachable!()
    };
    assert!(voipc_crypto::pair::reveal_ok(
        commitment, &ephemeral, &blind
    ));
    let code = voipc_crypto::pair::code(commitment, nonce, &ephemeral);
    (ephemeral, code)
}

/// Up to where the old device has told the relay no, after a whole ask.
async fn pair_said_no(old: &mut Client, m: &mut SignIn, c: &mut Client) {
    c.send(&m.pair_start().unwrap()).await;
    let (pair, commitment, _own, nonce) = pair_asked(old).await;
    pair_reveal(m, c).await;
    pair_revealed(old, &commitment, &nonce).await;
    old.send(&ClientMessage::Account(AccountRequest::PairDecline {
        pair,
    }))
    .await;
    let msg = c.next().await.unwrap();
    let steps = m.on_message(&msg).unwrap();
    assert!(matches!(steps[0], Step::PairRefused { .. }));
}

/// Runs what the machine returned, until the relay says the device is in.
async fn run_to_authenticated(m: &mut SignIn, c: &mut Client, steps: Vec<Step>) {
    for s in steps {
        match s {
            Step::Send(out) => c.send(&out).await,
            Step::Keys => {
                let ik = m.identity().unwrap().public_key().serialize().to_vec();
                let b = PreKeyBundleData {
                    identity_key: ik,
                    ..bundle()
                };
                c.send(&m.keys(b)).await;
            }
            _ => panic!("unexpected step"),
        }
    }
    c.expect("Authenticated", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;
}

/// The new device up to `ProviderChoice`.
async fn new_device(state: &Arc<ServerState>) -> (SignIn, Client) {
    let (url, code, ticket) = open_page(state).await;
    browser(state, &url, &code).await;
    let (mut m, first) = SignIn::start(
        "",
        Method::Provider {
            ticket,
            invite: None,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(state, &first).await;
    let msg = c.next().await.unwrap();
    let steps = m.on_message(&msg).unwrap();
    assert!(matches!(
        steps[0],
        Step::ProviderChoice { claim: false, .. }
    ));
    (m, c)
}

#[tokio::test]
async fn the_other_device_hands_the_vault_key_over_when_the_codes_match() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut old, signed, _) = claimed(&state).await;
    let (mut m, mut c) = new_device(&state).await;
    c.send(&m.pair_start().unwrap()).await;
    let (pair, commitment, own, nonce) = pair_asked(&mut old).await;
    let code = pair_reveal(&mut m, &mut c).await;
    let (ephemeral, old_code) = pair_revealed(&mut old, &commitment, &nonce).await;
    assert_eq!(code, old_code, "both work out the same");

    let wrapped = voipc_crypto::pair::wrap_dek(
        &own,
        &ephemeral,
        &signed.vault.dek(),
        &signed.relay_id,
        &signed.name,
        &commitment,
    )
    .unwrap();
    old.send(&ClientMessage::Account(AccountRequest::PairApprove {
        pair,
        wrapped,
    }))
    .await;
    let msg = c.next().await.unwrap();
    let steps = m.on_message(&msg).unwrap();
    assert!(matches!(&steps[..], [Step::PairSame { code: asked, .. }] if *asked == code));
    let steps = m.pair_same(true).unwrap();
    run_to_authenticated(&mut m, &mut c, steps).await;
    assert_eq!(
        m.finish().unwrap().identity.public_key().serialize(),
        signed.identity.public_key().serialize()
    );
}

#[tokio::test]
async fn the_other_device_saying_no_leaves_the_choice_open() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut old, _, key) = claimed(&state).await;
    let (mut m, mut c) = new_device(&state).await;
    pair_said_no(&mut old, &mut m, &mut c).await;
    // Still waiting for an answer: the recovery key works
    let steps = m.provider_recovery(&key).unwrap();
    run_to_authenticated(&mut m, &mut c, steps).await;
}

/// W2-18: the relay waited for the old device without reading this one, so a new
/// device gone left the question up, and the next ask was declined behind it.
#[tokio::test]
async fn a_new_device_gone_ends_the_ask_on_the_other_device() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut old, _, _) = claimed(&state).await;
    let (mut m, mut c) = new_device(&state).await;
    c.send(&m.pair_start().unwrap()).await;
    let (pair, _) = pair_heard(&mut old).await;
    drop(c);
    let ended = old
        .expect("ended", |m| {
            matches!(reply(m), Some(AccountReply::PairEnded { .. }))
        })
        .await;
    assert!(
        matches!(ended, ServerMessage::Account(AccountReply::PairEnded { pair: p }) if p == pair)
    );
    assert!(relay_of(&state).pairs_open() == 0, "and its entry goes");
}

/// The same once the code is on screen: the second wait has it too.
#[tokio::test]
async fn a_new_device_gone_at_the_code_ends_the_ask_too() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut old, _, _) = claimed(&state).await;
    let (mut m, mut c) = new_device(&state).await;
    c.send(&m.pair_start().unwrap()).await;
    let (_, commitment, _own, nonce) = pair_asked(&mut old).await;
    pair_reveal(&mut m, &mut c).await;
    pair_revealed(&mut old, &commitment, &nonce).await;
    drop(c);
    old.expect("ended", |m| {
        matches!(reply(m), Some(AccountReply::PairEnded { .. }))
    })
    .await;
    assert!(relay_of(&state).pairs_open() == 0);
}

/// Measured on the native apps: asking again after a death failed within about
/// 1.2 s with "Your other device did not answer", the old device's session being
/// stuck on the first ask and so declining the second.
#[tokio::test]
async fn asking_again_right_after_a_death_reaches_the_person() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut old, signed, _) = claimed(&state).await;
    let info = voipc_protocol::types::AccountInfo {
        id: [1; 16],
        name: signed.name.clone(),
        scopes: Vec::new(),
        needs_2fa: false,
        totp_enabled: false,
    };
    let (mut session, _) = voipc_crypto::account_session::AccountSession::start(
        signed,
        &info,
        Default::default(),
        false,
        false,
        PROTOCOL_VERSION,
    );
    let hear = |msg: ServerMessage| match msg {
        ServerMessage::Account(r) => r,
        _ => unreachable!(),
    };
    let is_pair = |m: &ServerMessage| {
        matches!(
            reply(m),
            Some(AccountReply::PairAsked { .. } | AccountReply::PairEnded { .. })
        )
    };

    let (mut m, mut c) = new_device(&state).await;
    c.send(&m.pair_start().unwrap()).await;
    let a = session.on_reply(&hear(old.expect("asked", is_pair).await));
    assert_eq!(a.emit[0].0, "account-pair-look");
    drop(c);
    let a = session.on_reply(&hear(old.expect("ended", is_pair).await));
    assert_eq!(
        a.emit[0].0, "account-pair-ended",
        "the stale question closes"
    );

    let (mut m, mut c) = new_device(&state).await;
    c.send(&m.pair_start().unwrap()).await;
    let a = session.on_reply(&hear(old.expect("asked again", is_pair).await));
    assert_eq!(
        a.emit[0].0, "account-pair-look",
        "and the next one is heard"
    );
    assert!(a.send.is_empty(), "not declined: {:?}", a.send);
    // The control: the new device is still waiting, nothing refused it
    let said = tokio::time::timeout(Duration::from_millis(300), c.next()).await;
    assert!(said.is_err(), "the new device heard {:?}", said.unwrap());
    let _ = m.pairing();
}

/// A new device that dies with no hang-up (a killed app, a lost network) leaves its
/// ask open for up to half a minute. Asking again in that time reached the old device
/// behind it, which declined for being busy, and the new device read "said no".
#[tokio::test]
async fn a_new_ask_ends_the_one_before_it() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut old, signed, _) = claimed(&state).await;
    let info = voipc_protocol::types::AccountInfo {
        id: [1; 16],
        name: signed.name.clone(),
        scopes: Vec::new(),
        needs_2fa: false,
        totp_enabled: false,
    };
    let (mut session, _) = voipc_crypto::account_session::AccountSession::start(
        signed,
        &info,
        Default::default(),
        false,
        false,
        PROTOCOL_VERSION,
    );
    let hear = |msg: ServerMessage| match msg {
        ServerMessage::Account(r) => r,
        _ => unreachable!(),
    };
    let is_pair = |m: &ServerMessage| {
        matches!(
            reply(m),
            Some(AccountReply::PairAsked { .. } | AccountReply::PairEnded { .. })
        )
    };

    // Still connected as far as the relay knows
    let (mut dead, mut dead_c) = new_device(&state).await;
    dead_c.send(&dead.pair_start().unwrap()).await;
    let a = session.on_reply(&hear(old.expect("asked", is_pair).await));
    assert_eq!(a.emit[0].0, "account-pair-look");

    let (mut m, mut c) = new_device(&state).await;
    c.send(&m.pair_start().unwrap()).await;
    let a = session.on_reply(&hear(old.expect("the first ask's end", is_pair).await));
    assert_eq!(
        a.emit.first().map(|e| e.0),
        Some("account-pair-ended"),
        "the first ask stayed open: {:?}",
        a.send
    );
    let a = session.on_reply(&hear(old.expect("the second ask", is_pair).await));
    assert_eq!(a.emit[0].0, "account-pair-look", "the person hears it");
    assert!(a.send.is_empty(), "declined behind the first: {:?}", a.send);
    assert_eq!(relay_of(&state).pairs_open(), 1, "the one ask is open");
    // The control: nothing told the new device no
    let said = tokio::time::timeout(Duration::from_millis(300), c.next()).await;
    assert!(said.is_err(), "the new device heard {:?}", said.unwrap());
    // A first device that was alive after all hears that it is over
    let msg = dead_c.next().await.unwrap();
    let steps = dead.on_message(&msg).unwrap();
    assert!(
        matches!(&steps[..], [Step::PairRefused { reason }] if reason.contains("did not answer"))
    );
    let _ = m.pairing();
}

#[tokio::test]
async fn saying_no_before_looking_tells_the_new_device() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut old, _, _) = claimed(&state).await;
    let (mut m, mut c) = new_device(&state).await;
    c.send(&m.pair_start().unwrap()).await;
    let (pair, _) = pair_heard(&mut old).await;
    old.send(&ClientMessage::Account(AccountRequest::PairDecline {
        pair,
    }))
    .await;
    let msg = c.next().await.unwrap();
    let steps = m.on_message(&msg).unwrap();
    let Step::PairRefused { reason } = &steps[0] else {
        panic!("no refusal")
    };
    assert!(reason.contains("said no"), "{reason}");
    old.expect("ended", |m| {
        matches!(reply(m), Some(AccountReply::PairEnded { .. }))
    })
    .await;
}

/// The old device now waits for the person before it answers, which takes longer
/// than a step. A real wait: tokio's test-util is not on here.
#[tokio::test]
async fn the_relay_waits_longer_than_a_step_for_a_person_to_look() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut old, _, _) = claimed(&state).await;
    let (mut m, mut c) = new_device(&state).await;
    c.send(&m.pair_start().unwrap()).await;
    let (pair, _) = pair_heard(&mut old).await;
    tokio::time::sleep(Duration::from_secs(31)).await;
    let (_, nonce) = voipc_crypto::pair::answer_key();
    old.send(&ClientMessage::Account(AccountRequest::PairNonce {
        pair,
        nonce,
    }))
    .await;
    pair_reveal(&mut m, &mut c).await;
}

/// A frame while the relay waits for the other device: an honest device sends none.
#[tokio::test]
async fn a_frame_during_the_wait_ends_the_pairing() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut old, _, _) = claimed(&state).await;
    let (mut m, mut c) = new_device(&state).await;
    c.send(&m.pair_start().unwrap()).await;
    pair_heard(&mut old).await;
    c.send(&m.pair_start().unwrap()).await;
    old.expect("ended", |m| {
        matches!(reply(m), Some(AccountReply::PairEnded { .. }))
    })
    .await;
}

/// Two asks said no to, and the one that goes through: without the answers given
/// back that is 8 on one connection, and "Too many sign-in attempts" after both
/// devices said yes.
#[tokio::test]
async fn a_refused_ask_gives_back_its_answers() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut old, signed, _) = claimed(&state).await;
    let (mut m, mut c) = new_device(&state).await;
    pair_said_no(&mut old, &mut m, &mut c).await;
    pair_said_no(&mut old, &mut m, &mut c).await;

    c.send(&m.pair_start().unwrap()).await;
    let (pair, commitment, own, nonce) = pair_asked(&mut old).await;
    pair_reveal(&mut m, &mut c).await;
    let (ephemeral, _) = pair_revealed(&mut old, &commitment, &nonce).await;
    let wrapped = voipc_crypto::pair::wrap_dek(
        &own,
        &ephemeral,
        &signed.vault.dek(),
        &signed.relay_id,
        &signed.name,
        &commitment,
    )
    .unwrap();
    old.send(&ClientMessage::Account(AccountRequest::PairApprove {
        pair,
        wrapped,
    }))
    .await;
    let msg = c.next().await.unwrap();
    m.on_message(&msg).unwrap();
    let steps = m.pair_same(true).unwrap();
    run_to_authenticated(&mut m, &mut c, steps).await;
}

/// The control for the above: an ask past the limit gives nothing back, or a
/// client could spin on one connection for as long as it liked.
#[tokio::test]
async fn an_ask_past_the_limit_gives_nothing_back() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_old, _, _) = claimed(&state).await;
    let (mut m, mut c) = new_device(&state).await;
    let relay = relay_of(&state);
    let user = relay
        .store()
        .user_by_username("deedee")
        .await
        .unwrap()
        .unwrap();
    for _ in 0..3 {
        assert!(relay.spend_pair_ask(user.id));
    }
    for _ in 0..8 {
        // Past the last answer it allows, the relay ends the sign-in without reading
        // on: on a slow machine the connection is gone before this goes (CI run
        // 43094865296), and its words are what the next read gets
        c.send_unless_closed(&m.pair_start().unwrap()).await;
        match c.next().await {
            Some(ServerMessage::AuthStep(AuthStep::PairRefused { reason })) => {
                assert!(reason.contains("Too many"), "{reason}")
            }
            Some(ServerMessage::AuthError { reason }) => {
                assert!(reason.contains("Too many sign-in"), "{reason}");
                return;
            }
            other => panic!("{other:?}"),
        }
    }
    panic!("eight asks past the limit, on one connection");
}

/// A stranger with the provider account must not be able to wear the person
/// down with questions on their other device.
#[tokio::test]
async fn asking_the_other_device_is_rate_limited() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_old, _, _) = claimed(&state).await;
    let (mut m, mut c) = new_device(&state).await;
    let relay = relay_of(&state);
    let user = relay
        .store()
        .user_by_username("deedee")
        .await
        .unwrap()
        .unwrap();
    for _ in 0..3 {
        assert!(relay.spend_pair_ask(user.id));
    }
    c.send(&m.pair_start().unwrap()).await;
    let msg = c.next().await.unwrap();
    let steps = m.on_message(&msg).unwrap();
    let Step::PairRefused { reason } = &steps[0] else {
        panic!("asked past the limit")
    };
    assert!(reason.contains("Too many"), "{reason}");
}

#[tokio::test]
async fn nobody_answers_a_pairing_for_another_account() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut old, _, _) = claimed(&state).await;
    let (mut m, mut c) = new_device(&state).await;
    let (mut mallory, _) = register(&state, "mallory").await;
    c.send(&m.pair_start().unwrap()).await;
    let ServerMessage::Account(AccountReply::PairAsked { pair, .. }) = old
        .expect("asked", |m| {
            matches!(reply(m), Some(AccountReply::PairAsked { .. }))
        })
        .await
    else {
        unreachable!()
    };
    for msg in [
        AccountRequest::PairDecline { pair },
        AccountRequest::PairApprove {
            pair,
            wrapped: vec![1; 93],
        },
        AccountRequest::PairNonce {
            pair,
            nonce: vec![1; voipc_crypto::pair::NONCE_LEN],
        },
    ] {
        mallory.send(&ClientMessage::Account(msg)).await;
    }
    // The next thing the new device hears is the real device's nonce
    tokio::time::sleep(Duration::from_millis(100)).await;
    let nonce = vec![3u8; voipc_crypto::pair::NONCE_LEN];
    old.send(&ClientMessage::Account(AccountRequest::PairNonce {
        pair,
        nonce: nonce.clone(),
    }))
    .await;
    let Some(ServerMessage::AuthStep(AuthStep::PairNonce { nonce: got })) = c.next().await else {
        panic!("somebody else answered")
    };
    assert_eq!(got, nonce);
}

// ── The first vault's key ──

/// A new sign-in by the same person, up to its `ProviderSigned`.
async fn back_at_the_choice(state: &Arc<ServerState>) -> (SignIn, Client, bool) {
    let (url, code, ticket) = open_page(state).await;
    browser(state, &url, &code).await;
    let (mut m, first) = SignIn::start(
        "",
        Method::Provider {
            ticket,
            invite: None,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(state, &first).await;
    let msg = c.next().await.unwrap();
    let steps = m.on_message(&msg).unwrap();
    let [Step::ProviderChoice { claim, .. }] = &steps[..] else {
        panic!("no choice")
    };
    let claim = *claim;
    (m, c, claim)
}

/// A first sign-in up to the claim's message: the key on screen, nothing sent.
async fn at_the_key(state: &Arc<ServerState>) -> (SignIn, Client, String, Vec<Step>) {
    let (url, code, ticket) = open_page(state).await;
    browser(state, &url, &code).await;
    let (mut m, first) = SignIn::start(
        "",
        Method::Provider {
            ticket,
            invite: None,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(state, &first).await;
    let msg = c.next().await.unwrap();
    let mut steps = m.on_message(&msg).unwrap();
    if matches!(steps[0], Step::ProviderSignup { .. }) {
        let out = m.provider_signup("deedee").unwrap();
        c.send(&out).await;
        let msg = c.next().await.unwrap();
        steps = m.on_message(&msg).unwrap();
    }
    assert!(matches!(steps[0], Step::ProviderChoice { claim: true, .. }));
    let key = m.provider_claim_key().unwrap();
    let steps = m.provider_claim().unwrap();
    (m, c, key, steps)
}

/// Sends what the claim's steps say, keys included.
async fn send_claim(m: &mut SignIn, c: &mut Client, steps: Vec<Step>) {
    for s in steps {
        match s {
            Step::Send(out) => c.send(&out).await,
            Step::Keys => {
                let ik = m.identity().unwrap().public_key().serialize().to_vec();
                let b = PreKeyBundleData {
                    identity_key: ik,
                    ..bundle()
                };
                c.send(&m.keys(b)).await;
            }
            _ => panic!("unexpected step"),
        }
    }
}

/// W1-10: the store happened and the session was refused after it. The key the
/// person was shown opens what got stored, and nothing else does.
#[tokio::test]
async fn a_claim_refused_afterwards_opens_with_the_key_shown() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut m, mut c, key, steps) = at_the_key(&state).await;
    let user = relay_of(&state)
        .store()
        .user_by_username("deedee")
        .await
        .unwrap()
        .unwrap();
    state.bans.insert(
        crate::bans::Key::Account(user.id.0),
        crate::bans::Ban {
            id: 1,
            label: "deedee".into(),
            reason: "not today".into(),
            by: "server shell".into(),
            created_at: 1_800_000_000,
            expires_at: None,
            addr: None,
            alias: None,
        },
    );
    send_claim(&mut m, &mut c, steps).await;
    let refused = loop {
        match c.next().await {
            Some(ServerMessage::Authenticated { .. }) => panic!("signed in past the ban"),
            Some(ServerMessage::Refused { text, .. }) => break text,
            Some(ServerMessage::AuthError { reason }) => break reason,
            Some(_) => {}
            None => panic!("closed with no reason"),
        }
    };
    assert!(refused.contains("banned"), "{refused}");
    state.bans.clear();

    let (mut m, mut c, claim) = back_at_the_choice(&state).await;
    assert!(
        !claim,
        "the vault was stored, so the relay asks what opens it"
    );
    // The control: a key that is not the one shown opens nothing
    assert!(m.provider_recovery(&[0x55; 32]).is_err());
    let shown = voipc_crypto::account::recovery_parse(&key).unwrap();
    let steps = m.provider_recovery(&shown).unwrap();
    run_to_authenticated(&mut m, &mut c, steps).await;
}

/// The same when the connection is what goes, once the vault is stored.
#[tokio::test]
async fn a_cut_after_the_claim_opens_with_the_key_shown() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_m, mut c, key, mut steps) = at_the_key(&state).await;
    let user = relay_of(&state)
        .store()
        .user_by_username("deedee")
        .await
        .unwrap()
        .unwrap();
    let Step::Send(claim) = steps.remove(0) else {
        panic!("no claim")
    };
    c.send(&claim).await;
    for _ in 0..200 {
        if relay_of(&state).identity(user.id).await.unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(relay_of(&state).identity(user.id).await.unwrap().is_some());
    drop(c);

    let (mut m, mut c, claim) = back_at_the_choice(&state).await;
    assert!(!claim);
    assert!(m.provider_recovery(&[0x55; 32]).is_err());
    let shown = voipc_crypto::account::recovery_parse(&key).unwrap();
    let steps = m.provider_recovery(&shown).unwrap();
    run_to_authenticated(&mut m, &mut c, steps).await;
}

/// Two devices at the key with the account unopened: the first claim counts, and
/// the other is told its key is dead.
#[tokio::test]
async fn the_claim_that_comes_second_says_its_key_is_dead() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut m, mut c, _, steps) = at_the_key(&state).await;
    let (mut m2, mut c2, _, steps2) = at_the_key(&state).await;
    send_claim(&mut m, &mut c, steps).await;
    c.expect("Authenticated", |x| {
        matches!(x, ServerMessage::Authenticated { .. })
    })
    .await;
    send_claim(&mut m2, &mut c2, steps2).await;
    let Some(ServerMessage::AuthError { reason }) = c2.next().await else {
        panic!("no refusal")
    };
    assert!(reason.contains("does not count"), "{reason}");
}

// ── A signed-in account's providers ──

#[tokio::test]
async fn a_password_account_links_with_its_password_and_unlinks_again() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    *subject.lock().unwrap() = "3003".into();
    let (mut c, _, _) = register_with(&state, "wendy").await;
    c.send(&ClientMessage::Account(AccountRequest::ProviderList))
        .await;
    let ServerMessage::Account(AccountReply::Providers {
        offered,
        linked,
        has_password,
    }) = c.expect("list", |m| reply(m).is_some()).await
    else {
        panic!("no list")
    };
    assert_eq!(offered, [ProviderKind::Discord]);
    assert!(linked.is_empty() && has_password);

    // Without the password: no
    c.send(&ClientMessage::Account(AccountRequest::ProviderStart {
        kind: ProviderKind::Discord,
        link: true,
        secret: None,
        totp: None,
        recovery_code: None,
    }))
    .await;
    assert!(matches!(
        c.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));

    password_again(&mut c, &state, "wendy").await;
    c.send(&ClientMessage::Account(AccountRequest::ProviderStart {
        kind: ProviderKind::Discord,
        link: true,
        secret: None,
        totp: None,
        recovery_code: None,
    }))
    .await;
    let ServerMessage::Account(AccountReply::ProviderBrowser { url, code }) =
        c.expect("page", |m| reply(m).is_some()).await
    else {
        panic!("no page")
    };
    assert_eq!(browser(&state, &url, &code).await, StatusCode::OK);
    assert!(matches!(
        c.expect("done", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::ProviderDone { link: true, .. })
    ));
    c.send(&ClientMessage::Account(AccountRequest::ProviderList))
        .await;
    let ServerMessage::Account(AccountReply::Providers { linked, .. }) =
        c.expect("list", |m| reply(m).is_some()).await
    else {
        panic!("no list")
    };
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0].kind, ProviderKind::Discord);

    password_again(&mut c, &state, "wendy").await;
    c.send(&ClientMessage::Account(AccountRequest::ProviderUnlink {
        kind: ProviderKind::Discord,
        secret: None,
        totp: None,
        recovery_code: None,
    }))
    .await;
    assert!(matches!(
        c.expect("unlinked", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::ProviderUnlinked { .. })
    ));
}

/// Nothing but this provider signs this account in: it stays.
#[tokio::test]
async fn the_last_way_in_cannot_be_unlinked() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut c, _, _) = claimed(&state).await;
    // Prove it with the provider first: a password-less account's recent sign-in
    c.send(&ClientMessage::Account(AccountRequest::ProviderStart {
        kind: ProviderKind::Discord,
        link: false,
        secret: None,
        totp: None,
        recovery_code: None,
    }))
    .await;
    let ServerMessage::Account(AccountReply::ProviderBrowser { url, code }) =
        c.expect("page", |m| reply(m).is_some()).await
    else {
        panic!("no page")
    };
    browser(&state, &url, &code).await;
    assert!(matches!(
        c.expect("done", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::ProviderDone { link: false, .. })
    ));
    c.send(&ClientMessage::Account(AccountRequest::ProviderUnlink {
        kind: ProviderKind::Discord,
        secret: None,
        totp: None,
        recovery_code: None,
    }))
    .await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        c.expect("refused", |m| reply(m).is_some()).await
    else {
        panic!("the last way in went")
    };
    assert!(reason.contains("leave no"), "{reason}");
}

/// A move signs up far more than an ordinary hour does, and raising the
/// setting has to raise both of l4f's limits it passes through.
#[test]
fn signups_per_hour_raises_the_attempts_limit_too() {
    let mut cfg = ServerConfig::default().accounts;
    cfg.signups_per_hour = 2000;
    let limits = crate::accounts::l4f_config(&cfg, [0; 16]).signup;
    assert_eq!(limits.max_accounts_per_hour, 2000);
    assert_eq!(limits.max_attempts_per_hour, 2000);
    cfg.signups_per_hour = 5;
    let limits = crate::accounts::l4f_config(&cfg, [0; 16]).signup;
    assert_eq!(limits.max_attempts_per_hour, 60, "never below l4f's own");
}

#[test]
fn public_url_is_checked() {
    let with = |url: &str| {
        let mut c = ServerConfig::default();
        c.accounts.mode = AccountsMode::Optional;
        c.accounts.public_url = url.into();
        c.validate().is_ok()
    };
    assert!(with("https://voice.example.org:9987"));
    assert!(with(""));
    assert!(!with("http://voice.example.org"));
    assert!(!with("https://voice.example.org/"));
    assert!(!with("https://voice.example.org/x"));
    assert!(!with("https://"));
}

// ── The move from Discord: a run on the relay, and the accounts it makes ──

mod import;
