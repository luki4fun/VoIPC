use super::*;
use crate::accounts::provider::{self, NOT_YET};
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
    provider::callback(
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
    provider::confirm(state, form.as_bytes(), LO).await.status()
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
        let typed = provider::confirm(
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
    let bare = provider::callback(&state, "/account/oauth/discord/cb", &format!("state={s}"));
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
        provider::confirm(&state, form.as_bytes(), LO),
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
    let page = provider::confirm(state, form.as_bytes(), LO).await;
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
    assert!(page.contains(provider::APP_GONE), "{page}");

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
    let gone = provider::callback(
        &state,
        "/account/oauth/discord/cb",
        "state=nothing&code=abc",
    );
    assert_eq!(gone.status(), StatusCode::GONE);
    let (url, _, _) = open_page(&state).await;
    let other = provider::callback(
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
    let err = provider::claim(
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
    provider::claim(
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

mod import {
    use super::*;
    use std::sync::atomic::Ordering;
    use voipc_protocol::discord;
    use voipc_protocol::messages::{AdminOp, AdminReply};
    use voipc_protocol::types::{
        ArchiveAction, ArchiveReaction, ArchiveRow, ArchiveScope, ArchiveTarget, ChannelGate,
        ChannelInfo, Emote, GroupInfo, ImportAttachment, ImportBan, ImportCategory, ImportChannel,
        ImportGate, ImportMember, ImportMessage, ImportOptions, ImportReaction, ImportRole,
        ImportThread, ImportUndoCounts, ModRow, MoveAccount, MoveFilter, MoveState, PowerRow,
        IMPORT_BODY_BYTES,
    };

    const GUILD: &str = "81384788765712384";
    const GUILD_ID: u64 = 81_384_788_765_712_384;
    const DAY: i64 = 86_400;

    fn all_on() -> ImportOptions {
        ImportOptions {
            channels: true,
            roles: true,
            permissions: true,
            members: true,
            bans: true,
            emotes: true,
            messages: true,
            threads: true,
            pins: true,
            reactions: true,
            anonymise: true,
            acknowledged: true,
        }
    }

    fn begin_op(guild: &str) -> AdminOp {
        AdminOp::ImportBegin {
            guild_id: guild.into(),
            options: all_on(),
            backup_taken: false,
        }
    }

    fn code(secret: &[u8]) -> String {
        format!(
            "{:06}",
            l4f_accounts::totp::code_at(secret, l4f_accounts::util::now() / 30 + 1)
        )
    }

    /// The next answer to an admin step.
    async fn answer(c: &mut Client) -> AccountReply {
        let ServerMessage::Account(r) = c.expect("the answer", admin_answer).await else {
            unreachable!()
        };
        r
    }

    async fn op(c: &mut Client, step: AdminOp, code: Option<String>) -> AccountReply {
        c.send(&admin_op(step, code)).await;
        answer(c).await
    }

    fn refusal_of(r: &AccountReply) -> String {
        match r {
            AccountReply::Error { reason, .. } => reason.clone(),
            other => panic!("not refused: {other:?}"),
        }
    }

    fn frame_refusal(r: &AccountReply) -> String {
        match r {
            AccountReply::Admin(AdminReply::ImportRefused { reason, channel }) => {
                assert_eq!(*channel, None, "this stops the run");
                reason.clone()
            }
            other => panic!("not refused: {other:?}"),
        }
    }

    /// `ImportBegun`, after the copy.
    async fn begun(c: &mut Client) -> (i64, bool, Option<String>) {
        match answer(c).await {
            AccountReply::Admin(AdminReply::ImportBegun {
                run,
                resumed,
                backup,
            }) => (run, resumed, backup),
            other => panic!("not begun: {other:?}"),
        }
    }

    /// A new run of `GUILD`, taking the code.
    async fn begin(c: &mut Client, secret: &[u8]) -> i64 {
        let asked = op(c, begin_op(GUILD), Some(code(secret))).await;
        let AccountReply::Admin(AdminReply::ImportBackingUp { run }) = asked else {
            panic!("not backing up: {asked:?}")
        };
        assert_eq!(begun(c).await.0, run);
        run
    }

    /// An admin who has begun a run.
    async fn running(state: &Arc<ServerState>) -> (Client, Vec<u8>, i64) {
        let (mut ann, _, secret) = admin_account(state, "ann").await;
        let run = begin(&mut ann, &secret).await;
        (ann, secret, run)
    }

    async fn end(c: &mut Client, run: i64) {
        let done = op(
            c,
            AdminOp::ImportEnd {
                run,
                report: "{}".into(),
            },
            None,
        )
        .await;
        assert!(
            matches!(done, AccountReply::Admin(AdminReply::ImportEnded { run: r }) if r == run),
            "{done:?}"
        );
    }

    fn role(dc_id: u64, name: &str, permissions: u64) -> ImportRole {
        ImportRole {
            dc_id,
            name: name.into(),
            color: 0x11_22_33,
            position: 1,
            hoist: true,
            permissions,
        }
    }

    fn member(dc_id: u64, username: &str, roles: &[u64]) -> ImportMember {
        ImportMember {
            dc_id,
            username: username.into(),
            shown_as: String::new(),
            joined_at: 1_400_000_000,
            roles: roles.to_vec(),
        }
    }

    struct RolesDone {
        made: u32,
        updated: u32,
        skipped: Vec<String>,
        power_changed: Vec<String>,
    }

    async fn roles(c: &mut Client, run: i64, rows: Vec<ImportRole>) -> RolesDone {
        let r = op(c, AdminOp::ImportRoles { run, roles: rows }, None).await;
        match r {
            AccountReply::Admin(AdminReply::ImportRolesDone {
                made,
                updated,
                skipped,
                power_changed,
            }) => RolesDone {
                made,
                updated,
                skipped,
                power_changed,
            },
            other => panic!("{other:?}"),
        }
    }

    #[derive(Debug, Default, PartialEq)]
    struct MembersDone {
        made: u32,
        updated: u32,
        left_out: u32,
        nicknames_dropped: u32,
        unlinked: u32,
        kept_power: u32,
        failed: Vec<String>,
    }

    async fn members(c: &mut Client, run: i64, rows: Vec<ImportMember>) -> MembersDone {
        let r = op(c, AdminOp::ImportMembers { run, members: rows }, None).await;
        match r {
            AccountReply::Admin(AdminReply::ImportMembersDone {
                made,
                updated,
                left_out,
                nicknames_dropped,
                unlinked,
                kept_power,
                failed,
            }) => MembersDone {
                made,
                updated,
                left_out,
                nicknames_dropped,
                unlinked,
                kept_power,
                failed,
            },
            other => panic!("{other:?}"),
        }
    }

    async fn bans(c: &mut Client, run: i64, ids: &[u64]) -> (u32, u32, Vec<String>) {
        let rows = ids
            .iter()
            .map(|dc_id| ImportBan { dc_id: *dc_id })
            .collect();
        let r = op(c, AdminOp::ImportBans { run, bans: rows }, None).await;
        match r {
            AccountReply::Admin(AdminReply::ImportBansDone {
                made,
                converted,
                claimed,
                ..
            }) => (made, converted, claimed),
            other => panic!("{other:?}"),
        }
    }

    async fn modlog(c: &mut Client) -> Vec<ModRow> {
        match op(c, AdminOp::ModLog { before: 0 }, None).await {
            AccountReply::Admin(AdminReply::ModLog { rows, .. }) => rows,
            other => panic!("{other:?}"),
        }
    }

    async fn waiting(c: &mut Client) -> Vec<PowerRow> {
        match op(c, AdminOp::PowerWaiting { offset: 0 }, None).await {
            AccountReply::Admin(AdminReply::PowerWaiting { rows, .. }) => rows,
            other => panic!("{other:?}"),
        }
    }

    /// Each table migrations 0006 to 0010 made, with rows in the 1.11.0 fixture.
    const FIXTURE_1_11_TABLES: &[&str] = &[
        "voipc_channels",
        "voipc_categories",
        "voipc_group_style",
        "voipc_profiles",
        "voipc_invite_links",
        "voipc_modlog",
        "voipc_restrictions",
        "voipc_imports",
        "voipc_import_items",
        "voipc_import_cursors",
        "voipc_placeholders",
        "voipc_import_groups",
        "voipc_power_waiting",
        "voipc_import_excluded",
        "voipc_archive",
        "voipc_archive_wishes",
        "voipc_writers",
        "voipc_chains",
        "voipc_seats",
        "voipc_seals",
        "voipc_bucket_lists",
        "voipc_log",
        "voipc_wraps",
    ];

    async fn count(state: &ServerState, sql: &str) -> i64 {
        crate::accounts::raw(state.accounts.as_ref().unwrap(), sql)
            .await
            .unwrap()
    }

    async fn sql(state: &ServerState, sql: &str) {
        crate::accounts::raw(state.accounts.as_ref().unwrap(), sql)
            .await
            .unwrap();
    }

    /// An account that chose a `dc-` name when sign-up still took one: 1.11.1 refuses
    /// those (W1-30), and an older database can hold one, so the move's second name stays.
    async fn chose_before(state: &Arc<ServerState>, name: &str) {
        let stand_in = format!("pre-{}", &name[3..]);
        register(state, &stand_in).await;
        let rename =
            format!("UPDATE acct_users SET username = '{name}' WHERE username = '{stand_in}'");
        sql(state, &rename).await;
    }

    async fn account(state: &ServerState, name: &str) -> l4f_accounts::model::User {
        relay_of(state)
            .store()
            .user_by_username(name)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("no account {name}"))
    }

    async fn groups_of(state: &ServerState, name: &str) -> Vec<String> {
        let user = account(state, name).await;
        relay_of(state)
            .store()
            .user_roles(user.id)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.name)
            .collect()
    }

    async fn a_group(state: &ServerState, name: &str) -> l4f_accounts::model::Role {
        relay_of(state)
            .store()
            .role_by_name(name)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("no group {name}"))
    }

    /// Someone at Discord's page as `dc_id` goes through to "First time here".
    async fn come(
        state: &Arc<ServerState>,
        subject: &Mutex<String>,
        dc_id: u64,
        names: &[&str],
    ) -> Result<(Client, voipc_crypto::account::SignedIn), String> {
        *subject.lock().unwrap() = dc_id.to_string();
        let (url, code, ticket) = open_page(state).await;
        assert_eq!(browser(state, &url, &code).await, StatusCode::OK);
        sign_in_with(state, ticket, None, Choice::Claim, names).await
    }

    /// As `come`, to where a placeholder's first sign-in is asked for a name.
    async fn at_the_name(
        state: &Arc<ServerState>,
        subject: &Mutex<String>,
        dc_id: u64,
    ) -> (Client, SignIn, String, String) {
        *subject.lock().unwrap() = dc_id.to_string();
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
        let Step::ProviderSignup {
            suggestion,
            problem,
        } = steps.remove(0)
        else {
            panic!("no name asked for")
        };
        (c, m, suggestion, problem)
    }

    /// A `*` account at the door of a relay where nobody may sign up without an invite.
    async fn invited_admin(state: &Arc<ServerState>, name: &str) -> (Client, Vec<u8>) {
        let relay = state.accounts.clone().unwrap();
        let ctx = relay.ctx(LO, "test");
        let invite = relay
            .accounts
            .invite_create_as_host(&ctx, Some(name), 1)
            .await
            .unwrap();
        let mut c = open_account(
            state,
            name,
            AccountStart::Register {
                invite: Some(invite),
            },
        )
        .await;
        assert!(matches!(
            c.next().await,
            Some(ServerMessage::AuthStep(AuthStep::Salt { .. }))
        ));
        c.send(&ClientMessage::AuthContinue(AuthContinue::RegisterKey {
            login_key: test_key().public_key().to_vec(),
            altcha: String::new(),
            ts: String::new(),
            vault: vec![reset_slot()],
        }))
        .await;
        c.send(&keys(&IDENTITY, false)).await;
        let ServerMessage::Authenticated {
            account: Some(info),
            ..
        } = c
            .expect("Authenticated", |m| {
                matches!(m, ServerMessage::Authenticated { .. })
            })
            .await
        else {
            panic!("no account")
        };
        relay
            .accounts
            .grant_role_as_host(&ctx, AccountId(info.id), "admin")
            .await
            .unwrap();
        let secret = totp_on(&mut c).await;
        (c, secret)
    }

    use voipc_crypto::account::{Method, SignIn, Step};

    /// Someone holding `scopes` through a group of their own, with codes on.
    async fn holder(
        state: &Arc<ServerState>,
        name: &str,
        scopes: &[&str],
    ) -> (Client, AccountInfo, Vec<u8>) {
        let the_group = format!("{name}-g");
        group(state, &the_group, None, scopes).await;
        let (mut c, info) = register(state, name).await;
        let relay = state.accounts.clone().unwrap();
        relay
            .accounts
            .grant_role_as_host(&relay.ctx(LO, "test"), AccountId(info.id), &the_group)
            .await
            .unwrap();
        let secret = totp_on(&mut c).await;
        settled(&mut c).await;
        (c, info, secret)
    }

    // ── A run ──

    #[tokio::test]
    async fn only_star_imports() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, secret) = admin_account(&state, "ann").await;
        let full = discord::FINE_SCOPES;
        let holders: [(&str, &[&str]); 3] = [
            ("chan", &["voipc:channels"]),
            ("roly", &["roles:admin", "users:admin", "users:read"]),
            // All an ADMINISTRATOR's twin can ever hold
            ("twin", full),
        ];
        for (name, scopes) in holders {
            let (mut c, info, secret) = holder(&state, name, scopes).await;
            for step in [
                AdminOp::ImportFacts,
                AdminOp::ImportCursors { after: 0 },
                AdminOp::ArchiveWishes { after: None },
                AdminOp::ImportReport { run: 1 },
                AdminOp::PowerWaiting { offset: 0 },
                AdminOp::PowerAnswer {
                    id: info.id,
                    group: "x".into(),
                    grant: true,
                },
                AdminOp::MoveStatus,
                AdminOp::MoveExcluded {
                    after: String::new(),
                },
                AdminOp::MoveExclude {
                    dc_id: "1".into(),
                    on: true,
                    erase: true,
                },
                AdminOp::ImportUndoPreview { run: 1 },
                AdminOp::ImportUndo { run: 1 },
                AdminOp::ArchiveDelete {
                    target: ArchiveTarget::Author { id: "1".into() },
                },
            ] {
                let r = op(&mut c, step, Some(code(&secret))).await;
                assert!(refusal_of(&r).contains("Only an admin"), "{name}: {r:?}");
            }
            let r = op(&mut c, begin_op(GUILD), Some(code(&secret))).await;
            assert_eq!(refusal_of(&r), "Only an admin may import.", "{name}");
            for step in [
                AdminOp::ImportRoles {
                    run: 1,
                    roles: vec![],
                },
                AdminOp::ImportMembers {
                    run: 1,
                    members: vec![],
                },
                AdminOp::ImportBans {
                    run: 1,
                    bans: vec![],
                },
                AdminOp::ImportCategories {
                    run: 1,
                    rows: vec![],
                },
                AdminOp::ImportChannels {
                    run: 1,
                    rows: vec![],
                },
                AdminOp::ImportEmote {
                    run: 1,
                    dc_id: 1,
                    name: "wave".into(),
                },
                AdminOp::ImportThreads {
                    run: 1,
                    rows: vec![],
                },
                AdminOp::ImportMessages {
                    run: 1,
                    channel: 1,
                    thread: None,
                    high: 1,
                    rows: vec![],
                },
                AdminOp::ImportEnd {
                    run: 1,
                    report: "{}".into(),
                },
            ] {
                let r = op(&mut c, step, None).await;
                assert_eq!(frame_refusal(&r), "Only an admin may import.", "{name}");
            }
        }
        assert_eq!(
            count(&state, "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports").await,
            0
        );
        // The control: `*` passes all of these
        let r = op(&mut ann, AdminOp::ImportFacts, None).await;
        assert!(matches!(
            r,
            AccountReply::Admin(AdminReply::ImportFacts { .. })
        ));
        begin(&mut ann, &secret).await;

        // A token admin has no account to ask as
        let mut token = connect(&state, "tok#1234", LO).await;
        token
            .send(&ClientMessage::AdminLogin {
                token: "test-admin-token".into(),
            })
            .await;
        settled(&mut token).await;
        token.send(&admin_op(AdminOp::ImportFacts, None)).await;
        let refused = token
            .expect("refused", |m| {
                matches!(m, ServerMessage::Account(AccountReply::Error { .. }))
            })
            .await;
        assert!(
            format!("{refused:?}").contains("Sign in with an account"),
            "{refused:?}"
        );
    }

    #[tokio::test]
    async fn bulk_without_begin_is_refused() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, _) = admin_account(&state, "ann").await;
        for step in [
            AdminOp::ImportRoles {
                run: 1,
                roles: vec![],
            },
            AdminOp::ImportMembers {
                run: 1,
                members: vec![],
            },
            AdminOp::ImportBans {
                run: 1,
                bans: vec![],
            },
            AdminOp::ImportCategories {
                run: 1,
                rows: vec![],
            },
            AdminOp::ImportChannels {
                run: 1,
                rows: vec![],
            },
            AdminOp::ImportEmote {
                run: 1,
                dc_id: 1,
                name: "a".into(),
            },
            AdminOp::ImportThreads {
                run: 1,
                rows: vec![],
            },
            AdminOp::ImportMessages {
                run: 1,
                channel: 1,
                thread: None,
                high: 1,
                rows: vec![],
            },
            AdminOp::ImportEnd {
                run: 1,
                report: "{}".into(),
            },
        ] {
            let r = op(&mut ann, step, None).await;
            assert!(frame_refusal(&r).contains("not open"), "{r:?}");
        }
    }

    #[tokio::test]
    async fn begin_takes_a_code_and_bulk_does_not() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, secret) = admin_account(&state, "ann").await;
        let r = op(&mut ann, begin_op(GUILD), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::StepUp)),
            "{r:?}"
        );
        let none = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports";
        assert_eq!(count(&state, none).await, 0, "nothing before the code");
        assert!(modlog(&mut ann).await.is_empty(), "nothing before the code");
        let r = op(&mut ann, begin_op(GUILD), Some("000000".into())).await;
        refusal_of(&r);
        assert_eq!(count(&state, none).await, 0, "nor on a wrong one");

        let run = begin(&mut ann, &secret).await;
        let rows = modlog(&mut ann).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, "import");
        assert_eq!(rows[0].actor, "ann");
        assert!(rows[0].detail.contains(GUILD), "{}", rows[0].detail);
        // The frames take none, however long a run takes
        let done = roles(&mut ann, run, vec![]).await;
        assert_eq!(done.made, 0);
    }

    /// W2-31: a refusal named no step, and an app asking from two places could not tell
    /// whose it was. `AdminAsk` numbers every answer, the late `ImportBegun` too.
    #[tokio::test]
    async fn every_answer_to_a_numbered_ask_carries_its_number() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, secret) = admin_account(&state, "ann").await;
        let numbered = |ask: u32, op: AdminOp, code: Option<String>| {
            ClientMessage::Account(AccountRequest::AdminAsk { ask, op, code })
        };
        async fn next(c: &mut Client) -> (u32, AccountReply) {
            let ServerMessage::Account(AccountReply::Asked { ask, reply }) = c
                .expect("a numbered answer", |m| {
                    matches!(m, ServerMessage::Account(AccountReply::Asked { .. }))
                })
                .await
            else {
                unreachable!()
            };
            (ask, voipc_protocol::codec::decode_asked(&reply).unwrap())
        }
        ann.send(&numbered(5, AdminOp::ImportFacts, None)).await;
        let (ask, r) = next(&mut ann).await;
        assert_eq!(ask, 5);
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ImportFacts { .. })),
            "{r:?}"
        );
        ann.send(&numbered(6, AdminOp::ImportUndo { run: 999 }, None))
            .await;
        let (ask, r) = next(&mut ann).await;
        assert_eq!(ask, 6);
        assert!(
            refusal_of(&r).contains("No such run"),
            "a refusal too: {r:?}"
        );
        // The copy's answer comes later, on its own
        ann.send(&numbered(7, begin_op(GUILD), Some(code(&secret))))
            .await;
        let (ask, r) = next(&mut ann).await;
        assert_eq!(ask, 7);
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ImportBackingUp { .. })),
            "{r:?}"
        );
        let (ask, r) = next(&mut ann).await;
        assert_eq!(ask, 7);
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ImportBegun { .. })),
            "{r:?}"
        );
        // The control: unnumbered, as before 22
        let r = op(&mut ann, AdminOp::ImportFacts, None).await;
        assert!(matches!(
            r,
            AccountReply::Admin(AdminReply::ImportFacts { .. })
        ));
    }

    #[tokio::test]
    async fn a_wrong_run_id_is_refused() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let r = op(
            &mut ann,
            AdminOp::ImportRoles {
                run: run + 1,
                roles: vec![],
            },
            None,
        )
        .await;
        assert!(frame_refusal(&r).contains("not open"));
        assert_eq!(roles(&mut ann, run, vec![]).await.made, 0, "the control");
    }

    #[tokio::test]
    async fn a_second_session_is_refused_while_one_runs() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let (mut zed, _, secret) = admin_account(&state, "zed").await;
        let r = op(&mut zed, begin_op(GUILD), Some(code(&secret))).await;
        assert!(refusal_of(&r).contains("Another admin"), "{r:?}");
        // Nor by another guild, nor by knowing the run's id
        let r = op(&mut zed, begin_op("42"), Some(code(&secret))).await;
        assert!(refusal_of(&r).contains("Another admin"), "{r:?}");
        let r = op(&mut zed, AdminOp::ImportRoles { run, roles: vec![] }, None).await;
        assert!(frame_refusal(&r).contains("not open"), "{r:?}");
        // The dry-run says who is on it
        let AccountReply::Admin(AdminReply::ImportFacts { facts }) =
            op(&mut zed, AdminOp::ImportFacts, None).await
        else {
            panic!("no facts")
        };
        assert_eq!(facts.running, Some(run));
        assert_eq!(roles(&mut ann, run, vec![]).await.made, 0, "the control");
    }

    #[tokio::test]
    async fn a_dead_sessions_run_can_be_taken_over() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (ann, _, run) = running(&state).await;
        let ann_sid = state.sessions.iter().next().map(|s| *s.key()).unwrap();
        let (mut zed, _, secret) = admin_account(&state, "zed").await;
        drop(ann);
        for _ in 0..200 {
            if !state.sessions.contains_key(&ann_sid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !state.sessions.contains_key(&ann_sid),
            "ann's connection ended"
        );
        let AccountReply::Admin(AdminReply::ImportFacts { facts }) =
            op(&mut zed, AdminOp::ImportFacts, None).await
        else {
            panic!("no facts")
        };
        assert_eq!(facts.running, None, "nobody is on it now");
        assert_eq!(facts.unfinished, Some((run, GUILD.to_string())));

        let r = op(&mut zed, begin_op(GUILD), Some(code(&secret))).await;
        let AccountReply::Admin(AdminReply::ImportBegun {
            run: same,
            resumed: true,
            backup: Some(_),
        }) = r
        else {
            panic!("not taken over: {r:?}")
        };
        assert_eq!(same, run);
        assert_eq!(roles(&mut zed, run, vec![]).await.made, 0);
        assert_eq!(
            count(&state, "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports").await,
            1,
            "no second run"
        );
    }

    /// W2-6: Stop on the desktop ends only the driver, its session stays connected, and
    /// the wire has no word for a stop. The run then held the relay until that session left.
    #[tokio::test]
    async fn a_run_that_sends_nothing_for_a_while_can_be_taken_over() {
        use crate::accounts::import::RUN_IDLE;
        let quiet_for = |state: &Arc<ServerState>, d: Duration| {
            let state = state.clone();
            async move {
                let mut active = state.import.lock().await;
                let a = active.as_mut().unwrap();
                a.last = std::time::Instant::now().checked_sub(d).unwrap();
            }
        };
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        assert_eq!(roles(&mut ann, run, vec![]).await.made, 0);
        let (mut zed, _, secret) = admin_account(&state, "zed").await;
        // Quiet, but not for long enough: the control
        quiet_for(&state, RUN_IDLE - Duration::from_secs(60)).await;
        let r = op(&mut zed, begin_op(GUILD), Some(code(&secret))).await;
        assert!(refusal_of(&r).contains("Another admin"), "{r:?}");
        assert!(
            refusal_of(&r).contains("15 minutes"),
            "it says how it ends: {r:?}"
        );
        let r = op(&mut zed, AdminOp::ImportUndo { run }, Some(code(&secret))).await;
        assert!(refusal_of(&r).contains("Another admin"), "{r:?}");
        // A frame starts the wait again
        quiet_for(&state, RUN_IDLE + Duration::from_secs(60)).await;
        assert_eq!(roles(&mut ann, run, vec![]).await.made, 0);
        let r = op(&mut zed, begin_op(GUILD), Some(code(&secret))).await;
        assert!(refusal_of(&r).contains("Another admin"), "{r:?}");

        quiet_for(&state, RUN_IDLE + Duration::from_secs(60)).await;
        let AccountReply::Admin(AdminReply::ImportFacts { facts }) =
            op(&mut zed, AdminOp::ImportFacts, None).await
        else {
            panic!("no facts")
        };
        assert_eq!(facts.running, None, "nobody is on it now");
        let r = op(&mut zed, begin_op(GUILD), Some(code(&secret))).await;
        let AccountReply::Admin(AdminReply::ImportBegun {
            run: same,
            resumed: true,
            ..
        }) = r
        else {
            panic!("not taken over: {r:?}")
        };
        assert_eq!(same, run);
        assert_eq!(roles(&mut zed, run, vec![]).await.made, 0);
        // The quiet one's next frame finds its run gone, and its driver stops
        let r = op(&mut ann, AdminOp::ImportRoles { run, roles: vec![] }, None).await;
        assert!(frame_refusal(&r).contains("not open"), "{r:?}");
    }

    /// W2-26: a run stopped, two newer runs of another server made their copies, and
    /// the first one's went. Resumed, it got a copy of what it had done so far, named as
    /// one from before it, and that went at once too.
    #[tokio::test]
    async fn a_run_resumed_after_its_copy_went_keeps_a_new_one_named_for_what_it_is() {
        let (state, db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, first) = running(&state).await;
        for _ in 2..=3 {
            let asked = op(&mut ann, begin_op("42"), None).await;
            let AccountReply::Admin(AdminReply::ImportBackingUp { run }) = asked else {
                panic!("not backing up: {asked:?}")
            };
            assert_eq!(begun(&mut ann).await.0, run);
            end(&mut ann, run).await;
        }
        let copy = |infix: &str, run: i64| format!("{}{infix}{run}", db.0.display());
        let exists = |p: &str| std::path::Path::new(p).exists();
        assert!(!exists(&copy(".before-import-", first)), "dropped");

        let asked = op(&mut ann, begin_op(GUILD), None).await;
        assert!(
            matches!(asked, AccountReply::Admin(AdminReply::ImportBackingUp { run }) if run == first),
            "{asked:?}"
        );
        let (run, resumed, backup) = begun(&mut ann).await;
        assert_eq!((run, resumed), (first, true));
        let backup = backup.unwrap();
        assert_eq!(backup, copy(".before-resuming-import-", first));
        assert!(exists(&backup), "and it stays");
        assert!(exists(&copy(".before-import-", 3)));
    }

    #[tokio::test]
    async fn a_cut_begins_again_with_a_code_and_no_second_copy() {
        let (state, db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let copy = format!("{}.before-import-{run}", db.0.display());
        let made = std::fs::metadata(&copy).unwrap().modified().unwrap();
        // The same session asks again: within its ten minutes, the same answer
        let r = op(&mut ann, begin_op(GUILD), None).await;
        let AccountReply::Admin(AdminReply::ImportBegun {
            run: same,
            resumed: true,
            backup,
        }) = r
        else {
            panic!("{r:?}")
        };
        assert_eq!((same, backup.as_deref()), (run, Some(copy.as_str())));
        assert_eq!(std::fs::metadata(&copy).unwrap().modified().unwrap(), made);
        let rows = modlog(&mut ann).await;
        assert_eq!(rows.len(), 2, "each begin says so");
        assert!(rows[0].detail.contains("again"), "{}", rows[0].detail);

        // Only so many copies are kept: one that went is made again, named for what it
        // holds
        std::fs::remove_file(&copy).unwrap();
        let r = op(&mut ann, begin_op(GUILD), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ImportBackingUp { run: r }) if r == run),
            "{r:?}"
        );
        let again = format!("{}.before-resuming-import-{run}", db.0.display());
        assert_eq!(begun(&mut ann).await, (run, true, Some(again.clone())));
        assert!(std::path::Path::new(&again).exists());

        // Another guild's is a run of its own
        let r = op(&mut ann, begin_op("42"), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ImportBackingUp { run: r }) if r != run)
        );
        begun(&mut ann).await;
    }

    #[tokio::test]
    async fn losing_star_stops_the_next_frame() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let (_zed, _, _) = admin_account(&state, "zed").await;
        assert_eq!(roles(&mut ann, run, vec![]).await.made, 0, "the control");
        let ann_id = account(&state, "ann").await.id.0;
        give(&state, ann_id, "admin", false).await;
        settled(&mut ann).await;
        let r = op(&mut ann, AdminOp::ImportRoles { run, roles: vec![] }, None).await;
        assert_eq!(frame_refusal(&r), "Only an admin may import.");
    }

    #[tokio::test]
    async fn backup_is_private_and_named_by_the_relay_and_two_are_kept() {
        let (state, db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, first) = running(&state).await;
        let path = |run: i64| format!("{}.before-import-{run}", db.0.display());
        assert!(std::path::Path::new(&path(first)).exists());
        let l4f_accounts::store::Store::Lite(b) = relay_of(&state).store() else {
            panic!("these tests run on SQLite")
        };
        let kept: Option<String> =
            sqlx::query_scalar("SELECT backup FROM voipc_imports WHERE id = $1")
                .bind(first)
                .fetch_one(&b.0)
                .await
                .unwrap();
        assert_eq!(kept.as_deref(), Some(path(first).as_str()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path(first)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "it holds everything");
        }
        assert!(!std::path::Path::new(&format!("{}.part", path(first))).exists());
        // It is a database, holding what was there
        let copy = l4f_accounts::store::Store::connect(&format!("sqlite://{}", path(first)))
            .await
            .unwrap();
        assert!(copy.user_by_username("ann").await.unwrap().is_some());
        drop(copy);
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path(first)));
        }

        end(&mut ann, first).await;
        let second = op(&mut ann, begin_op(GUILD), None).await;
        let AccountReply::Admin(AdminReply::ImportBackingUp { run: second }) = second else {
            panic!("{second:?}")
        };
        let (_, resumed, backup) = begun(&mut ann).await;
        assert!(!resumed, "the last one was finished");
        assert_eq!(backup.as_deref(), Some(path(second).as_str()));
        end(&mut ann, second).await;
        assert!(std::path::Path::new(&path(first)).exists(), "two are kept");
        let third = op(&mut ann, begin_op(GUILD), None).await;
        let AccountReply::Admin(AdminReply::ImportBackingUp { run: third }) = third else {
            panic!("{third:?}")
        };
        begun(&mut ann).await;
        assert!(!std::path::Path::new(&path(first)).exists(), "and only two");
        assert!(std::path::Path::new(&path(second)).exists());
        assert!(std::path::Path::new(&path(third)).exists());
    }

    /// The run stays, without its copy, and nothing can be sent in it. The next begin
    /// makes the copy it never got.
    #[tokio::test]
    async fn a_copy_that_fails_refuses_the_run_and_the_next_begin_tries_again() {
        let (state, db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, secret) = admin_account(&state, "ann").await;
        // Where the copy starts, so it cannot
        let part = format!("{}.before-import-1.part", db.0.display());
        std::fs::create_dir(&part).unwrap();
        let r = op(&mut ann, begin_op(GUILD), Some(code(&secret))).await;
        assert!(
            matches!(
                r,
                AccountReply::Admin(AdminReply::ImportBackingUp { run: 1 })
            ),
            "{r:?}"
        );
        let r = answer(&mut ann).await;
        assert!(refusal_of(&r).contains("could not be copied"), "{r:?}");
        let r = op(
            &mut ann,
            AdminOp::ImportRoles {
                run: 1,
                roles: vec![],
            },
            None,
        )
        .await;
        assert!(frame_refusal(&r).contains("not open"), "{r:?}");

        std::fs::remove_dir(&part).unwrap();
        let r = op(&mut ann, begin_op(GUILD), None).await;
        assert!(
            matches!(
                r,
                AccountReply::Admin(AdminReply::ImportBackingUp { run: 1 })
            ),
            "{r:?}"
        );
        let (run, resumed, backup) = begun(&mut ann).await;
        assert_eq!((run, resumed), (1, true));
        assert!(backup.is_some());
        assert_eq!(roles(&mut ann, run, vec![]).await.made, 0);
    }

    #[tokio::test]
    async fn a_finished_or_undone_run_takes_no_rows() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        end(&mut ann, run).await;
        let again = |run| AdminOp::ImportMembers {
            run,
            members: vec![member(5, "eve", &[])],
        };
        let r = op(&mut ann, again(run), None).await;
        assert!(frame_refusal(&r).contains("not open"), "{r:?}");
        // Whoever holds it: marked undone while it runs
        let r = op(&mut ann, begin_op(GUILD), None).await;
        let AccountReply::Admin(AdminReply::ImportBackingUp { run: next }) = r else {
            panic!("{r:?}")
        };
        begun(&mut ann).await;
        sql(
            &state,
            &format!("UPDATE voipc_imports SET undone_at = 1 WHERE id = {next}"),
        )
        .await;
        let r = op(&mut ann, again(next), None).await;
        assert!(frame_refusal(&r).contains("not open"), "{r:?}");
        assert_eq!(
            count(
                &state,
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders"
            )
            .await,
            0
        );
    }

    #[tokio::test]
    async fn no_modlog_row_no_run() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, secret) = admin_account(&state, "ann").await;
        sql(&state, "DROP TABLE voipc_modlog").await;
        let r = op(&mut ann, begin_op(GUILD), Some(code(&secret))).await;
        assert!(refusal_of(&r).contains("could not be kept"), "{r:?}");
        assert_eq!(
            count(&state, "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports").await,
            0
        );
    }

    #[tokio::test]
    async fn a_relay_nobody_can_sign_in_to_takes_no_import() {
        let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
        let (mut ann, _, secret) = admin_account(&state, "ann").await;
        let AccountReply::Admin(AdminReply::ImportFacts { facts }) =
            op(&mut ann, AdminOp::ImportFacts, None).await
        else {
            panic!("no facts")
        };
        assert!(!facts.discord_sign_in);
        let r = op(&mut ann, begin_op(GUILD), Some(code(&secret))).await;
        assert!(refusal_of(&r).contains("Discord application"), "{r:?}");
    }

    #[tokio::test]
    async fn cloud_off_refuses_messages_and_nothing_else() {
        let (state, _db, _) = relay_then(RegistrationMode::Open, |c, _| {
            c.accounts.cloud = false;
        })
        .await;
        let (mut ann, _, secret) = admin_account(&state, "ann").await;
        let r = op(&mut ann, begin_op(GUILD), Some(code(&secret))).await;
        assert!(refusal_of(&r).contains("cloud = true"), "{r:?}");
        let without = AdminOp::ImportBegin {
            guild_id: GUILD.into(),
            options: ImportOptions {
                messages: false,
                ..all_on()
            },
            backup_taken: false,
        };
        let r = op(&mut ann, without, Some(code(&secret))).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ImportBackingUp { .. })),
            "{r:?}"
        );
        begun(&mut ann).await;
    }

    #[tokio::test]
    async fn a_guild_id_is_a_number_that_fits() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, _) = admin_account(&state, "ann").await;
        for bad in ["", "abc", "0", "-5", "18446744073709551615", "1 2"] {
            let r = op(&mut ann, begin_op(bad), None).await;
            assert!(refusal_of(&r).contains("not a Discord"), "{bad}: {r:?}");
        }
    }

    /// What an undo still has to take stays out of a new run's way: the channel would
    /// come back under the same key, and its old rows stay.
    #[tokio::test]
    async fn a_rerun_waits_while_an_undo_clears() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        end(&mut ann, run).await;
        sql(
            &state,
            &format!("UPDATE voipc_imports SET undone_at = 5 WHERE id = {run}"),
        )
        .await;
        let r = op(&mut ann, begin_op(GUILD), None).await;
        assert_eq!(refusal_of(&r), "Still clearing the last undo.");
        // Its archive rows are gone; a channel of it is not
        sql(
            &state,
            &format!(
                "UPDATE voipc_imports SET archive_done_at = 6 WHERE id = {run};
                     INSERT INTO voipc_import_items (kind, dc_id, import_id, local) VALUES (2, 9, {run}, 'c:dc-9')"
            ),
        )
        .await;
        let r = op(&mut ann, begin_op(GUILD), None).await;
        assert_eq!(refusal_of(&r), "Still clearing the last undo.");
        sql(&state, "DELETE FROM voipc_import_items").await;
        let r = op(&mut ann, begin_op(GUILD), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ImportBackingUp { .. })),
            "{r:?}"
        );
    }

    #[tokio::test]
    async fn the_facts_say_what_the_dry_run_needs() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let facts = |r: AccountReply| match r {
            AccountReply::Admin(AdminReply::ImportFacts { facts }) => facts,
            other => panic!("{other:?}"),
        };
        let f = facts(op(&mut ann, AdminOp::ImportFacts, None).await);
        assert!(f.backup_here && f.discord_sign_in && f.cloud && f.takes_guests);
        assert!(f.db_bytes.unwrap() > 0);
        assert_eq!(f.registration, Registration::Open);
        assert_eq!(f.public_url, "https://voice.example");
        assert_eq!((f.accounts, f.online), (1, 1));
        assert!(f.channel_list_bytes > 0 && f.channel_list_bytes < f.channel_list_limit);
        assert_eq!(f.max_categories, 200);
        assert_eq!(f.running, None, "ann's own is not in ann's way");
        assert_eq!(f.unfinished, Some((run, GUILD.to_string())));
        assert_eq!(f.last_options, Some(all_on()));

        // A delta starts from the newest run not undone
        end(&mut ann, run).await;
        sql(
            &state,
            "INSERT INTO voipc_imports (guild_id, by_name, started_at, finished_at, undone_at, options, archive_done_at)
                 VALUES (7, 'x', 1, 2, 3, '{\"broken\":1}', 3)",
        )
        .await;
        let f = facts(op(&mut ann, AdminOp::ImportFacts, None).await);
        assert_eq!(f.running, None);
        assert_eq!(f.unfinished, None);
        assert_eq!(f.last_options, Some(all_on()), "not the one undone");
    }

    #[tokio::test]
    async fn the_end_keeps_the_report_and_says_what_came() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(
            &mut ann,
            run,
            vec![role(11, "Crew", 0), role(12, "Mods", 2)],
        )
        .await;
        members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
        bans(&mut ann, run, &[2002]).await;
        let refused = |report: String| AdminOp::ImportEnd { run, report };
        let r = op(&mut ann, refused("not json".into()), None).await;
        assert!(frame_refusal(&r).contains("JSON"), "{r:?}");
        let big = format!("\"{}\"", "x".repeat(40 * 1024));
        let r = op(&mut ann, refused(big), None).await;
        assert!(frame_refusal(&r).contains("40 KiB"), "{r:?}");
        // Those left it open
        let r = op(&mut ann, AdminOp::ImportReport { run }, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ImportReport { ref report, .. }) if report.is_empty()),
            "{r:?}"
        );

        let r = op(&mut ann, refused(r#"{"notes":["kept"]}"#.into()), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ImportEnded { .. })),
            "{r:?}"
        );
        let r = op(&mut ann, AdminOp::ImportReport { run }, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ImportReport { ref report, .. }) if report.contains("kept")),
            "{r:?}"
        );
        let r = op(&mut ann, AdminOp::ImportReport { run: run + 9 }, None).await;
        refusal_of(&r);
        let log = modlog(&mut ann).await;
        assert_eq!(log[0].action, "import_done");
        assert_eq!(log[0].detail, "1 accounts, 2 groups, 1 bans");
        // Once
        let r = op(&mut ann, refused("{}".into()), None).await;
        assert!(frame_refusal(&r).contains("not open"), "{r:?}");
    }

    // ── Making accounts ──

    /// The sign-up gate is closed and the account is there all the same: the bytes it
    /// was written under are the ones a Discord sign-in looks up.
    #[tokio::test]
    async fn a_placeholder_signs_in_by_the_bytes_a_sign_in_looks_up() {
        for mode in [RegistrationMode::Invite, RegistrationMode::Closed] {
            let (state, _db, subject) = relay(mode).await;
            let (mut ann, secret) = invited_admin(&state, "ann").await;
            let run = begin(&mut ann, &secret).await;
            let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
            assert_eq!(done.made, 1, "{done:?}");
            let (_c, signed) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
            assert_eq!(signed.name, "dee");
            assert!(signed.recovery.is_some(), "a first sign-in");
            // Someone else's Discord: the door stays shut
            let refused = come(&state, &subject, 3003, &["eve"]).await.err();
            assert!(refused
                .unwrap()
                .contains("No account here uses that sign-in"));
        }
    }

    #[tokio::test]
    async fn an_import_writes_no_log_membership() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
        members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
        assert!(relay_of(&state)
            .placeholder_open(account(&state, "dee").await.id)
            .await
            .unwrap());
        for table in ["voipc_members", "voipc_pending"] {
            let n = format!("SELECT CAST(COUNT(*) AS BIGINT) FROM {table}");
            assert_eq!(count(&state, &n).await, 0, "{table}");
        }
    }

    #[tokio::test]
    async fn a_second_run_changes_nothing_it_should_not() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let shown = |name: &str| ImportMember {
            shown_as: name.into(),
            ..member(1001, "dee", &[])
        };
        let done = members(&mut ann, run, vec![shown("Dee One")]).await;
        assert_eq!(done.made, 1, "{done:?}");
        let first = account(&state, "dee").await;
        let name_of = |id: [u8; 16]| {
            let state = state.clone();
            async move {
                relay_of(&state)
                    .profiles(&[id])
                    .await
                    .unwrap()
                    .remove(0)
                    .name
            }
        };
        assert_eq!(name_of(first.id.0).await.as_deref(), Some("Dee One"));

        // Waiting: a nickname and a new Discord name
        let again = ImportMember {
            username: "renamed".into(),
            ..shown("Dee Two")
        };
        let done = members(&mut ann, run, vec![again.clone()]).await;
        assert_eq!((done.made, done.updated), (0, 1), "{done:?}");
        assert_eq!(account(&state, "dee").await.id, first.id, "same account");
        assert!(relay_of(&state)
            .store()
            .user_by_username("renamed")
            .await
            .unwrap()
            .is_none());
        assert_eq!(name_of(first.id.0).await.as_deref(), Some("Dee Two"));
        assert_eq!(
            count(
                &state,
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders"
            )
            .await,
            1
        );

        // Once opened it is theirs
        let (_c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        members(&mut ann, run, vec![shown("Dee Three")]).await;
        assert_eq!(name_of(first.id.0).await.as_deref(), Some("Dee Two"));
    }

    #[tokio::test]
    async fn a_run_that_died_between_writes_heals() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let id = account(&state, "dee").await.id;
        let no_cred = "DELETE FROM acct_credentials WHERE kind = 'oauth:discord'";
        // The account, and neither the row nor the way in
        sql(&state, "DELETE FROM voipc_placeholders").await;
        sql(&state, no_cred).await;
        let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        assert!(done.failed.is_empty(), "{done:?}");
        assert_eq!(
            account(&state, "dee").await.id,
            id,
            "found again, not a new one"
        );
        assert!(relay_of(&state).placeholder_open(id).await.unwrap());
        // The account and the row, no way in
        sql(&state, no_cred).await;
        let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        assert!(done.failed.is_empty(), "{done:?}");
        come(&state, &subject, 1001, &["dee"]).await.unwrap();
    }

    #[tokio::test]
    async fn an_account_already_linked_counts_as_claimed_and_keeps_its_name() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let (_w, wendy, _) = register_with(&state, "wendy").await;
        let id = AccountId(wendy.id);
        link_directly(&state, id, "2002").await;
        roles(&mut ann, run, vec![role(11, "Crew", 2)]).await;
        let done = members(
            &mut ann,
            run,
            vec![ImportMember {
                shown_as: "Nick".into(),
                ..member(2002, "wendy_on_discord", &[11])
            }],
        )
        .await;
        assert_eq!((done.made, done.updated), (0, 1), "{done:?}");
        assert_eq!(account(&state, "wendy").await.id, id);
        assert!(
            !relay_of(&state).placeholder_open(id).await.unwrap(),
            "opened"
        );
        assert!(groups_of(&state, "wendy")
            .await
            .contains(&"crew".to_string()));
        assert_eq!(
            relay_of(&state).profiles(&[id.0]).await.unwrap()[0].name,
            None
        );
        // It is on the list like anyone, and can be answered
        let row = waiting(&mut ann).await;
        assert_eq!((row[0].name.as_str(), row[0].claimed), ("wendy", true));
    }

    #[tokio::test]
    async fn someone_who_unlinked_is_not_linked_again() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        come(&state, &subject, 1001, &["dee"]).await.unwrap();
        sql(
            &state,
            "DELETE FROM acct_credentials WHERE kind = 'oauth:discord'",
        )
        .await;
        let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        assert_eq!(done.unlinked, 1, "{done:?}");
        assert_eq!(
            count(&state, "SELECT CAST(COUNT(*) AS BIGINT) FROM acct_credentials WHERE kind = 'oauth:discord'").await,
            0
        );
    }

    #[tokio::test]
    async fn a_nickname_that_would_pass_for_someone_is_dropped() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let rows = [
            ("@admin", 1u64, 1),
            ("bob#1234", 2, 1),
            ("ann", 3, 1),
            ("A nice name", 4, 0),
        ];
        for (shown, id, dropped) in rows {
            let done = members(
                &mut ann,
                run,
                vec![ImportMember {
                    shown_as: shown.into(),
                    ..member(5000 + id, &format!("person{id}"), &[])
                }],
            )
            .await;
            assert_eq!(done.nicknames_dropped, dropped, "{shown}");
            let who = account(&state, &format!("person{id}")).await;
            let name = relay_of(&state)
                .profiles(&[who.id.0])
                .await
                .unwrap()
                .remove(0)
                .name;
            assert_eq!(name.is_some(), dropped == 0, "{shown}");
        }
    }

    #[tokio::test]
    async fn a_role_named_admin_or_moderator_never_joins_the_built_in_group() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let before = (
            a_group(&state, "admin").await,
            a_group(&state, "moderator").await,
        );
        let done = roles(
            &mut ann,
            run,
            vec![
                role(111_111, "Admin", discord::ADMINISTRATOR),
                role(222_222, "Moderator", discord::KICK_MEMBERS),
                role(333_333, "user", 0),
            ],
        )
        .await;
        assert!(done.skipped.is_empty(), "{:?}", done.skipped);
        members(
            &mut ann,
            run,
            vec![member(1001, "dee", &[111_111, 222_222, 333_333])],
        )
        .await;
        let after = (
            a_group(&state, "admin").await,
            a_group(&state, "moderator").await,
        );
        assert_eq!(after.0.scopes, before.0.scopes);
        assert_eq!(after.1.scopes, before.1.scopes);
        let mut held = groups_of(&state, "dee").await;
        held.sort();
        assert_eq!(
            held,
            ["admin-111111", "moderator-222222", "user", "user-333333"]
        );
        // The names came from Discord's, so the control is that they read as such
        assert_eq!(
            a_group(&state, "admin-111111").await.badge.as_deref(),
            Some("Admin")
        );
        assert!(a_group(&state, "admin-111111").await.scopes.is_empty());
        assert_eq!(
            a_group(&state, "admin-111111-power").await.scopes,
            discord::FINE_SCOPES
        );
        assert!(a_group(&state, "admin-111111-power").await.badge.is_none());
        assert!(!a_group(&state, "admin-111111-power")
            .await
            .scopes
            .iter()
            .any(|s| s == "*"));
    }

    #[tokio::test]
    async fn at_most_200_rows() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let many = |n: u64| {
            (1..=n)
                .map(|i| member(5000 + i, "x", &[]))
                .collect::<Vec<_>>()
        };
        let r = op(
            &mut ann,
            AdminOp::ImportMembers {
                run,
                members: many(201),
            },
            None,
        )
        .await;
        assert!(frame_refusal(&r).contains("cannot be right"), "{r:?}");
        let r = op(
            &mut ann,
            AdminOp::ImportBans {
                run,
                bans: (1..=201).map(|dc_id| ImportBan { dc_id }).collect(),
            },
            None,
        )
        .await;
        assert!(frame_refusal(&r).contains("cannot be right"), "{r:?}");
        let r = op(
            &mut ann,
            AdminOp::ImportRoles {
                run,
                roles: (1..=201).map(|i| role(i, "x", 0)).collect(),
            },
            None,
        )
        .await;
        frame_refusal(&r);
        assert_eq!(
            count(
                &state,
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders"
            )
            .await,
            0,
            "refused whole"
        );
        // An id that does not fit the column, and one member with too many roles
        for bad in [
            member(u64::MAX, "x", &[]),
            member(0, "x", &[]),
            member(5, "x", &vec![1; 251]),
        ] {
            let r = op(
                &mut ann,
                AdminOp::ImportMembers {
                    run,
                    members: vec![bad],
                },
                None,
            )
            .await;
            frame_refusal(&r);
        }
        // The control: exactly at the limit
        let done = members(&mut ann, run, many(200)).await;
        assert_eq!(done.made, 200, "{done:?}");
    }

    #[tokio::test]
    async fn the_guilds_everyone_role_makes_no_group() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let done = roles(
            &mut ann,
            run,
            vec![
                role(GUILD_ID, "@everyone", discord::MENTION_EVERYONE),
                role(11, "Crew", 0),
            ],
        )
        .await;
        assert_eq!(done.skipped, ["@everyone"]);
        assert_eq!(done.made, 1, "the control");
        assert!(relay_of(&state)
            .store()
            .role_by_name("everyone")
            .await
            .unwrap()
            .is_none());
    }

    /// The owner's order: the top of Discord's list comes first, below what was here.
    #[tokio::test]
    async fn imported_groups_keep_discords_order_below_the_ones_here() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let mut top = role(11, "Top", 0);
        top.position = 9;
        let mut low = role(12, "Low", 0);
        low.position = 2;
        roles(&mut ann, run, vec![low, top]).await;
        let order: Vec<String> = relay_of(&state)
            .groups_in_order()
            .await
            .unwrap()
            .into_iter()
            .map(|(r, _)| r.name)
            .collect();
        let at = |name: &str| order.iter().position(|n| n == name).unwrap();
        assert!(
            at("admin") < at("top") && at("moderator") < at("top"),
            "{order:?}"
        );
        assert!(at("user") < at("top"), "{order:?}");
        assert!(at("top") < at("low"), "{order:?}");
        let looks = relay_of(&state).group_styles().await.unwrap();
        let top = looks.iter().find(|s| s.badge == "Top").unwrap();
        assert_eq!(top.color, Some(0x11_22_33));
        assert!(top.section, "Discord's hoist");
    }

    /// W2-24: a run stopped between making a group and its ledger row. The next run got
    /// "taken", made `<name>-<tail>` beside it, and no undo ever took the first.
    #[tokio::test]
    async fn a_group_a_stopped_run_made_is_taken_up_by_the_next() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let names = || async {
            let mut v: Vec<String> = relay_of(&state)
                .store()
                .roles()
                .await
                .unwrap()
                .into_iter()
                .map(|r| r.name)
                .collect();
            v.sort();
            v
        };
        let rows = || vec![role(11, "Mods", discord::KICK_MEMBERS), role(12, "Crew", 0)];
        assert_eq!(
            roles(&mut ann, run, rows()).await.made,
            3,
            "a twin for Mods"
        );
        let before = names().await;
        // Where it stopped: made, and not written down
        sql(&state, "DELETE FROM voipc_import_groups").await;
        // The control: one that differs is someone's own, and stays theirs
        sql(
            &state,
            "UPDATE acct_roles SET description = 'Ours' WHERE name = 'crew'",
        )
        .await;
        assert_eq!(roles(&mut ann, run, rows()).await.made, 3);
        let after = names().await;
        let new: Vec<_> = after.iter().filter(|n| !before.contains(n)).collect();
        assert_eq!(new.len(), 1, "{before:?} -> {after:?}");
        assert!(new[0].starts_with("crew-"), "{new:?}");
        assert_eq!(
            count(
                &state,
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_groups"
            )
            .await,
            3
        );
        // And an undo takes what the run made, the first group with it
        undo_all(&mut ann, run).await;
        let left = names().await;
        assert!(!left.iter().any(|n| n.starts_with("mods")), "{left:?}");
        assert!(left.contains(&"crew".to_string()), "{left:?}");
    }

    /// A member limit never comes of this: only a role that would not fit one list.
    #[tokio::test]
    async fn a_group_list_past_a_frame_skips_and_says_so() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let many = |from: u64, n: u64| {
            (from..from + n)
                .map(|i| {
                    let mut r = role(i, &format!("role number {i}"), discord::ADMINISTRATOR);
                    r.position = i as u32;
                    r
                })
                .collect::<Vec<_>>()
        };
        let a = roles(&mut ann, run, many(1000, 100)).await;
        let b = roles(&mut ann, run, many(2000, 200)).await;
        assert!(a.skipped.is_empty(), "{:?}", a.skipped);
        assert!(!b.skipped.is_empty(), "the control: this was too many");
        // The list goes out, whole
        let list = op(&mut ann, AdminOp::Groups, None).await;
        let AccountReply::Admin(AdminReply::Groups { groups }) = list else {
            panic!("{list:?}")
        };
        assert!(groups.len() > 100);
        // The top of the frame made it, the bottom is what was left out
        assert!(
            groups.iter().any(|g| g.name == "rolenumber2199"),
            "top kept"
        );
        assert!(
            b.skipped.iter().any(|s| s == "role number 2000"),
            "{:?}",
            b.skipped
        );
        // A role that does not fit is no reason to refuse its people
        let done = members(&mut ann, run, vec![member(1001, "dee", &[2000, 2199])]).await;
        assert_eq!(done.made, 1, "{done:?}");
        assert!(groups_of(&state, "dee")
            .await
            .contains(&"rolenumber2199".to_string()));
    }

    #[tokio::test]
    async fn the_moderator_widen_leaves_a_twin_alone() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(
            &mut ann,
            run,
            vec![role(11, "moderator-x", discord::KICK_MEMBERS)],
        )
        .await;
        let old: Vec<String> = ["voipc:ban", "voipc:channels", "voipc:kick"]
            .map(String::from)
            .to_vec();
        let store = relay_of(&state).store().clone();
        let twin = a_group(&state, "moderator-x-power").await;
        store.set_role_scopes(twin.id, &old).await.unwrap();
        let m = a_group(&state, "moderator").await;
        store.set_role_scopes(m.id, &old).await.unwrap();
        sql(&state, "DELETE FROM voipc_meta WHERE k = 'moderator_1_10'").await;
        let mut config = ServerConfig::default();
        config.accounts.mode = AccountsMode::Optional;
        crate::accounts::Relay::open_with(&config.accounts, store.clone(), &[9u8; 32])
            .await
            .unwrap();
        assert!(
            a_group(&state, "moderator").await.scopes.len() > 3,
            "the control: it widened"
        );
        assert_eq!(a_group(&state, "moderator-x-power").await.scopes, old);
    }

    /// An admin may give a Discord-made group Share history, and nothing else: it stays a
    /// plain group, handed out by the next import and kept through a claim, or the gates
    /// that name it would throw people out. The owner's ruling.
    #[tokio::test]
    async fn a_share_only_group_sits_on_an_imported_group() {
        const SHARE: &str = voipc_protocol::types::SHARE_HISTORY;
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, run) = running(&state).await;
        roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
        let save = |scopes: &[&str]| AdminOp::GroupSave {
            create: false,
            group: GroupInfo {
                name: "crew".into(),
                description: String::new(),
                badge: String::new(),
                scopes: scopes.iter().map(|s| s.to_string()).collect(),
                builtin: false,
            },
        };
        // The control: anything else is refused, for the -power group to carry
        let r = op(&mut ann, save(&[SHARE, "voipc:kick"]), Some(code(&secret))).await;
        assert!(matches!(r, AccountReply::Error { .. }), "{r:?}");
        assert!(a_group(&state, "crew").await.scopes.is_empty());
        let r = op(&mut ann, save(&[SHARE]), Some(code(&secret))).await;
        assert!(!matches!(r, AccountReply::Error { .. }), "saved: {r:?}");
        assert_eq!(a_group(&state, "crew").await.scopes, [SHARE]);

        // The next import still hands it out, and a claim keeps it
        members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
        assert!(groups_of(&state, "dee").await.contains(&"crew".to_string()));
        assert!(waiting(&mut ann).await.is_empty());
        let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        settled(&mut c).await;
        assert!(
            groups_of(&state, "dee").await.contains(&"crew".to_string()),
            "the claim leaves it"
        );
        assert!(
            waiting(&mut ann).await.is_empty(),
            "and it waits for nobody"
        );
        let user = account(&state, "dee").await;
        let sid = *state.account_sessions.get(&user.id.0).unwrap();
        let s = state.sessions.get(&sid).unwrap();
        let a = s.account.as_ref().unwrap();
        assert_eq!(a.scopes, [SHARE]);
        assert!(!s.is_moderator && a.standing.groups.contains(&"crew".to_string()));
    }

    /// Discord never says Share history, so an admin adding it to a held-back group
    /// changes nothing that a next import should report.
    #[tokio::test]
    async fn share_history_on_a_held_back_group_is_not_power_changed() {
        const SHARE: &str = voipc_protocol::types::SHARE_HISTORY;
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
        let twin = a_group(&state, "mods-power").await;
        relay_of(&state)
            .store()
            .set_role_scopes(twin.id, &["voipc:kick".to_string(), SHARE.to_string()])
            .await
            .unwrap();
        let done = roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
        assert!(done.power_changed.is_empty(), "{:?}", done.power_changed);
        // The control: what Discord does say still shows
        let done = roles(
            &mut ann,
            run,
            vec![role(
                11,
                "Mods",
                discord::KICK_MEMBERS | discord::BAN_MEMBERS,
            )],
        )
        .await;
        assert_eq!(done.power_changed, ["mods-power"]);
    }

    // ── Power ──

    /// The plan's own test. Someone holding the Discord account of an admin gets the
    /// name, the badge and the gates; nothing over anyone, codes or no codes, until the
    /// owner says so.
    #[tokio::test]
    async fn a_hijacked_placeholder_gets_badge_and_gates_and_no_power() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(
            &mut ann,
            run,
            vec![role(11, "Admins", discord::ADMINISTRATOR)],
        )
        .await;
        members(&mut ann, run, vec![member(1001, "boss", &[11])]).await;
        assert_eq!(waiting(&mut ann).await[0].name, "boss");

        let (mut c, _) = come(&state, &subject, 1001, &["boss"]).await.unwrap();
        settled(&mut c).await;
        let user = account(&state, "boss").await;
        let sid = *state.account_sessions.get(&user.id.0).unwrap();
        let power_of = |state: &ServerState| {
            let s = state.sessions.get(&sid).unwrap();
            let a = s.account.as_ref().unwrap();
            (
                a.scopes.clone(),
                a.standing.groups.clone(),
                s.can(Powers::KICK),
                s.is_moderator,
            )
        };
        let (scopes, standing, can_kick, is_mod) = power_of(&state);
        assert!(scopes.is_empty(), "{scopes:?}");
        assert!(standing.contains(&"admins".to_string()), "{standing:?}");
        assert!(!can_kick && !is_mod);
        assert!(state.passes(sid, &["admins".to_string()]), "the gate opens");
        let held = groups_of(&state, "boss").await;
        assert!(!held.iter().any(|g| g.ends_with("-power")), "{held:?}");
        // Codes change nothing: there is nothing for them to wake
        totp_on(&mut c).await;
        settled(&mut c).await;
        let (scopes, _, can_kick, _) = power_of(&state);
        assert!(scopes.is_empty() && !can_kick, "{scopes:?}");

        // The control: the owner's OK, and the same codes make it real
        let r = op(
            &mut ann,
            AdminOp::PowerAnswer {
                id: user.id.0,
                group: "admins-power".into(),
                grant: true,
            },
            None,
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
            "{r:?}"
        );
        settled(&mut c).await;
        let (scopes, _, can_kick, _) = power_of(&state);
        assert_eq!(scopes.len(), discord::FINE_SCOPES.len(), "{scopes:?}");
        assert!(can_kick);
        assert!(waiting(&mut ann).await.is_empty(), "answered");
    }

    #[tokio::test]
    async fn only_a_star_answers_and_it_takes_a_fresh_code() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, secret) = admin_account(&state, "ann").await;
        let scopes = ["users:admin", "users:read", "roles:admin"];
        let (mut hr, _, hr_secret) = holder(&state, "hr-person", &scopes).await;

        // The first thing `ann` does with a code is begin: another session has none
        let (mut zed, _, zed_secret) = admin_account(&state, "zed").await;
        let run = begin(&mut ann, &secret).await;
        roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
        members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
        come(&state, &subject, 1001, &["dee"]).await.unwrap();
        let id = account(&state, "dee").await.id.0;
        let answer_it = |grant| AdminOp::PowerAnswer {
            id,
            group: "mods-power".into(),
            grant,
        };
        let r = op(&mut hr, answer_it(true), Some(code(&hr_secret))).await;
        assert!(refusal_of(&r).contains("Only an admin"), "{r:?}");
        assert_eq!(waiting(&mut ann).await.len(), 1, "still waits");
        let r = op(&mut zed, answer_it(true), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::StepUp)),
            "{r:?}"
        );
        assert!(!groups_of(&state, "dee")
            .await
            .contains(&"mods-power".to_string()));
        let r = op(&mut zed, answer_it(true), Some(code(&zed_secret))).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
            "{r:?}"
        );
        assert!(groups_of(&state, "dee")
            .await
            .contains(&"mods-power".to_string()));
        let log = modlog(&mut zed).await;
        assert_eq!(log[0].action, "power_grant");
        assert_eq!(log[0].target, "dee");
        assert_eq!(log[0].detail, "mods-power");
        // No more to answer, and no group anyone can name
        let r = op(&mut zed, answer_it(true), None).await;
        assert!(refusal_of(&r).contains("not waiting"), "{r:?}");
        let r = op(
            &mut zed,
            AdminOp::PowerAnswer {
                id,
                group: "admin".into(),
                grant: true,
            },
            None,
        )
        .await;
        assert!(refusal_of(&r).contains("not waiting"), "{r:?}");
        assert!(!groups_of(&state, "dee")
            .await
            .contains(&"admin".to_string()));
    }

    #[tokio::test]
    async fn a_no_takes_no_code_and_gives_nothing() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let (mut zed, _, _) = admin_account(&state, "zed").await;
        roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
        members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
        let id = account(&state, "dee").await.id.0;
        let r = op(
            &mut zed,
            AdminOp::PowerAnswer {
                id,
                group: "mods-power".into(),
                grant: false,
            },
            None,
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { ref rows, .. }) if rows.is_empty()),
            "{r:?}"
        );
        assert!(!groups_of(&state, "dee")
            .await
            .contains(&"mods-power".to_string()));
        assert_eq!(modlog(&mut zed).await[0].action, "power_drop");
    }

    #[tokio::test]
    async fn an_answer_for_someone_unclaimed_is_refused() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
        members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
        let id = account(&state, "dee").await.id.0;
        let row = waiting(&mut ann).await;
        assert!(!row[0].claimed, "greyed on the list");
        assert_eq!(row[0].group, "mods-power");
        assert_eq!(row[0].badge, "Mods");
        assert_eq!(row[0].scopes, ["voipc:kick"]);
        let grant = AdminOp::PowerAnswer {
            id,
            group: "mods-power".into(),
            grant: true,
        };
        let r = op(&mut ann, grant.clone(), None).await;
        assert_eq!(refusal_of(&r), "Nobody has opened this account yet.");
        assert!(!groups_of(&state, "dee")
            .await
            .contains(&"mods-power".to_string()));
        // The control: the same answer once someone has opened it
        come(&state, &subject, 1001, &["dee"]).await.unwrap();
        let row = waiting(&mut ann).await;
        assert!(row[0].claimed);
        let r = op(&mut ann, grant, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
            "{r:?}"
        );
    }

    #[tokio::test]
    async fn grant_refuses_power_on_an_unclaimed_placeholder_and_a_zero_scope_group_passes() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(
            &mut ann,
            run,
            vec![role(11, "Mods", discord::KICK_MEMBERS), role(12, "Crew", 0)],
        )
        .await;
        members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
        let id = account(&state, "dee").await.id.0;
        let grant = |group: &str| AdminOp::Grant {
            id,
            group: group.into(),
        };
        for power in ["mods-power", "admin", "moderator"] {
            let r = op(&mut ann, grant(power), None).await;
            assert_eq!(
                refusal_of(&r),
                "Nobody has opened this account yet.",
                "{power}"
            );
            assert!(!groups_of(&state, "dee").await.contains(&power.to_string()));
        }
        // A group with no privileges passes: no one gains anything
        let r = op(&mut ann, grant("crew"), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::User { .. })),
            "{r:?}"
        );
        // An opened account passes too, and it no longer waits for the owner's OK
        come(&state, &subject, 1001, &["dee"]).await.unwrap();
        assert_eq!(waiting(&mut ann).await.len(), 1);
        let r = op(&mut ann, grant("mods-power"), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::User { .. })),
            "{r:?}"
        );
        assert!(
            waiting(&mut ann).await.is_empty(),
            "given by hand, the list follows"
        );
    }

    #[tokio::test]
    async fn an_imported_groups_privileges_stay_empty() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
        let save = |name: &str, scopes: &[&str]| AdminOp::GroupSave {
            create: false,
            group: GroupInfo {
                name: name.into(),
                description: "x".into(),
                badge: String::new(),
                scopes: scopes.iter().map(|s| s.to_string()).collect(),
                builtin: false,
            },
        };
        for name in ["crew", " CREW "] {
            let r = op(&mut ann, save(name, &["voipc:kick"]), None).await;
            assert!(refusal_of(&r).contains("-power"), "{r:?}");
        }
        assert!(a_group(&state, "crew").await.scopes.is_empty());
        // Its text can change, and any other group's privileges can
        let r = op(&mut ann, save("crew", &[]), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
            "{r:?}"
        );
        group(&state, "mine", None, &[]).await;
        let r = op(&mut ann, save("mine", &["voipc:kick"]), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
            "{r:?}"
        );
        assert_eq!(a_group(&state, "mine").await.scopes, ["voipc:kick"]);
    }

    /// However it came to hold something, a group gets to nobody through an import.
    #[tokio::test]
    async fn a_plain_group_that_came_to_hold_power_is_given_to_nobody() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(
            &mut ann,
            run,
            vec![role(11, "Crew", 0), role(12, "Fans", 0)],
        )
        .await;
        let crew = a_group(&state, "crew").await;
        let scopes = ["voipc:kick".to_string()];
        let store = relay_of(&state).store();
        store.set_role_scopes(crew.id, &scopes).await.unwrap();
        members(&mut ann, run, vec![member(1001, "dee", &[11, 12])]).await;
        let held = groups_of(&state, "dee").await;
        assert!(!held.contains(&"crew".to_string()), "{held:?}");
        assert!(held.contains(&"fans".to_string()), "the control: {held:?}");
    }

    #[tokio::test]
    async fn a_rerun_never_widens_a_twin() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
        let done = roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
        assert!(
            done.power_changed.is_empty(),
            "the control: nothing changed"
        );
        assert_eq!((done.made, done.updated), (0, 1));
        let done = roles(
            &mut ann,
            run,
            vec![role(
                11,
                "Mods",
                discord::KICK_MEMBERS | discord::BAN_MEMBERS,
            )],
        )
        .await;
        assert_eq!(done.power_changed, ["mods-power"]);
        assert_eq!(a_group(&state, "mods-power").await.scopes, ["voipc:kick"]);
        // A role newly with power gets a twin, with nobody on it
        roles(&mut ann, run, vec![role(12, "Crew", 0)]).await;
        members(&mut ann, run, vec![member(1001, "dee", &[12])]).await;
        roles(&mut ann, run, vec![role(12, "Crew", discord::KICK_MEMBERS)]).await;
        assert_eq!(a_group(&state, "crew-power").await.scopes, ["voipc:kick"]);
        assert!(waiting(&mut ann).await.is_empty());
        // A badge follows, and a name stays: gates name groups by it
        let done = roles(
            &mut ann,
            run,
            vec![role(12, "Renamed", discord::KICK_MEMBERS)],
        )
        .await;
        assert_eq!(done.made, 0);
        assert_eq!(
            a_group(&state, "crew").await.badge.as_deref(),
            Some("Renamed")
        );
        assert!(relay_of(&state)
            .store()
            .role_by_name("renamed")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn a_rerun_mirrors_plain_groups_and_leaves_granted_power() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        group(&state, "mine", None, &[]).await;
        roles(
            &mut ann,
            run,
            vec![
                role(11, "Mods", discord::KICK_MEMBERS),
                role(12, "Vips", discord::BAN_MEMBERS),
                role(13, "Crew", 0),
            ],
        )
        .await;
        members(&mut ann, run, vec![member(1001, "dee", &[11, 12, 13])]).await;
        let (mut dee, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        settled(&mut dee).await;
        let id = account(&state, "dee").await.id;
        give(&state, id.0, "mine", true).await;
        let r = op(
            &mut ann,
            AdminOp::PowerAnswer {
                id: id.0,
                group: "mods-power".into(),
                grant: true,
            },
            None,
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { ref rows, .. }) if rows.len() == 1),
            "{r:?}"
        );

        // On Discord they lost all three
        let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        assert_eq!(done.kept_power, 1, "{done:?}");
        let held = groups_of(&state, "dee").await;
        assert!(
            !held.contains(&"mods".to_string()) && !held.contains(&"crew".to_string()),
            "{held:?}"
        );
        assert!(
            held.contains(&"mods-power".to_string()),
            "what the owner gave stays"
        );
        assert!(
            held.contains(&"mine".to_string()),
            "what was given here is no business of this"
        );
        assert!(
            waiting(&mut ann).await.is_empty(),
            "nothing waits for a role they lost"
        );
        // The session lives on: no power was taken
        dee.send(&ClientMessage::Ping { timestamp: 9 }).await;
        dee.expect("still here", |m| {
            matches!(m, ServerMessage::Pong { timestamp: 9 })
        })
        .await;
        assert_eq!(
            relay_of(&state)
                .accounts
                .sessions(id, l4f_accounts::util::now())
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn every_answer_writes_its_row_first() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
        members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
        come(&state, &subject, 1001, &["dee"]).await.unwrap();
        let id = account(&state, "dee").await.id.0;
        sql(&state, "ALTER TABLE voipc_modlog RENAME TO gone").await;
        for grant in [true, false] {
            let r = op(
                &mut ann,
                AdminOp::PowerAnswer {
                    id,
                    group: "mods-power".into(),
                    grant,
                },
                None,
            )
            .await;
            assert!(refusal_of(&r).contains("could not be kept"), "{r:?}");
        }
        assert!(!groups_of(&state, "dee")
            .await
            .contains(&"mods-power".to_string()));
        sql(&state, "ALTER TABLE gone RENAME TO voipc_modlog").await;
        assert_eq!(waiting(&mut ann).await.len(), 1, "it still waits");
    }

    /// The answer comes, whatever becomes of the person it was about. Each of these
    /// left the admin's panel waiting when their connection was on its way out.
    #[tokio::test]
    async fn a_change_to_someone_whose_connection_is_ending_still_answers() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        group(&state, "fans", None, &[]).await;
        roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
        members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
        let (_c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        let id = account(&state, "dee").await.id.0;
        let sid = *state.account_sessions.get(&id).unwrap();
        // What its writer going away leaves: a sender nobody reads
        state.sessions.get_mut(&sid).unwrap().control_tx =
            voipc_relay_control::ControlTx::placeholder();
        let r = op(
            &mut ann,
            AdminOp::Grant {
                id,
                group: "fans".into(),
            },
            None,
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::User { .. })),
            "{r:?}"
        );
        let r = op(
            &mut ann,
            AdminOp::Revoke {
                id,
                group: "fans".into(),
            },
            None,
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::User { .. })),
            "{r:?}"
        );
        let r = op(
            &mut ann,
            AdminOp::PowerAnswer {
                id,
                group: "mods-power".into(),
                grant: true,
            },
            None,
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
            "{r:?}"
        );
    }

    /// A database failing under a frame stops the driver at once, and nothing is lost.
    #[tokio::test]
    async fn a_frame_that_fails_answers() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        sql(&state, "ALTER TABLE voipc_placeholders RENAME TO gone").await;
        let r = op(
            &mut ann,
            AdminOp::ImportMembers {
                run,
                members: vec![member(1001, "dee", &[])],
            },
            None,
        )
        .await;
        assert!(frame_refusal(&r).contains("could not keep"), "{r:?}");
        sql(&state, "ALTER TABLE gone RENAME TO voipc_placeholders").await;
        assert_eq!(
            members(&mut ann, run, vec![member(1001, "dee", &[])])
                .await
                .made,
            1
        );
    }

    /// `admin reclaim`: the next to hold that Discord login may be someone else. Back to
    /// waiting, and no OK before someone has opened it again.
    #[tokio::test]
    async fn a_reclaimed_placeholder_holds_no_power_until_a_new_ok() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        group(&state, "mine", None, &["voipc:ban"]).await;
        roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
        members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
        let (dee, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        let user = account(&state, "dee").await;
        let grant = AdminOp::PowerAnswer {
            id: user.id.0,
            group: "mods-power".into(),
            grant: true,
        };
        let r = op(&mut ann, grant.clone(), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
            "{r:?}"
        );
        assert!(groups_of(&state, "dee")
            .await
            .contains(&"mods-power".to_string()));
        drop(dee);

        let relay = relay_of(&state);
        let ctx = relay.ctx(LO, "test");
        relay.reclaim(&ctx, &user).await.unwrap();
        assert!(!groups_of(&state, "dee")
            .await
            .contains(&"mods-power".to_string()));
        let row = waiting(&mut ann).await;
        assert_eq!(row.len(), 1, "it waits again");
        assert!(!row[0].claimed, "and for whoever opens it next");
        let r = op(&mut ann, grant.clone(), None).await;
        assert_eq!(refusal_of(&r), "Nobody has opened this account yet.");
        let by_hand = AdminOp::Grant {
            id: user.id.0,
            group: "mods-power".into(),
        };
        let r = op(&mut ann, by_hand, None).await;
        assert_eq!(refusal_of(&r), "Nobody has opened this account yet.");
        assert!(!groups_of(&state, "dee")
            .await
            .contains(&"mods-power".to_string()));
        // The plain group stays: it carries no power
        assert!(groups_of(&state, "dee").await.contains(&"mods".to_string()));

        // Someone opens it: a new OK is what it takes
        let (_again, signed) = come(&state, &subject, 1001, &[]).await.unwrap();
        assert_eq!(
            signed.name, "dee",
            "no name asked: it stays, contacts' pins know it"
        );
        assert!(!groups_of(&state, "dee")
            .await
            .contains(&"mods-power".to_string()));
        let r = op(&mut ann, grant, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
            "{r:?}"
        );
        assert!(groups_of(&state, "dee")
            .await
            .contains(&"mods-power".to_string()));

        // The control: an account the move does not know keeps its groups, as ever
        let (_w, _) = come(&state, &subject, 5005, &["wendy"]).await.unwrap();
        let w = account(&state, "wendy").await;
        give(&state, w.id.0, "mine", true).await;
        relay.reclaim(&ctx, &w).await.unwrap();
        assert!(groups_of(&state, "wendy")
            .await
            .contains(&"mine".to_string()));
    }

    /// Not only what came from Discord: whatever privileges the account held were given to
    /// the person before.
    #[tokio::test]
    async fn a_reclaim_holds_every_group_with_privileges_and_no_plain_one() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        group(&state, "reports", Some("R"), &["voipc:reports"]).await;
        group(&state, "fans", None, &[]).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let (dee, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        let user = account(&state, "dee").await;
        for name in ["moderator", "reports", "fans"] {
            let r = op(
                &mut ann,
                AdminOp::Grant {
                    id: user.id.0,
                    group: name.into(),
                },
                None,
            )
            .await;
            assert!(
                matches!(r, AccountReply::Admin(AdminReply::User { .. })),
                "{r:?}"
            );
        }
        drop(dee);

        let relay = relay_of(&state);
        relay.reclaim(&relay.ctx(LO, "test"), &user).await.unwrap();
        let held = groups_of(&state, "dee").await;
        assert!(held.contains(&"fans".to_string()), "{held:?}");
        assert!(!held.contains(&"moderator".to_string()), "{held:?}");
        assert!(!held.contains(&"reports".to_string()), "{held:?}");
        let rows = waiting(&mut ann).await;
        let mut names: Vec<&str> = rows.iter().map(|r| r.group.as_str()).collect();
        names.sort();
        assert_eq!(names, ["moderator", "reports"]);
        assert!(rows.iter().all(|r| !r.claimed), "{rows:?}");
        let shown = rows.iter().find(|r| r.group == "reports").unwrap();
        assert_eq!(shown.badge, "R", "no twin to take it from: its own");
        // The account's history says so
        let r = op(&mut ann, AdminOp::User { id: user.id.0 }, None).await;
        let AccountReply::Admin(AdminReply::User { audit, .. }) = &r else {
            panic!("{r:?}")
        };
        assert!(
            audit
                .iter()
                .any(|a| a.event == "role_revoke" && a.detail.starts_with("reports: waits")),
            "{audit:?}"
        );

        // Someone opens it: they hold neither until the OK, and then both
        let (_again, _) = come(&state, &subject, 1001, &[]).await.unwrap();
        let held = groups_of(&state, "dee").await;
        assert!(!held.contains(&"moderator".to_string()), "{held:?}");
        assert!(!held.contains(&"reports".to_string()), "{held:?}");
        for name in ["moderator", "reports"] {
            let r = op(
                &mut ann,
                AdminOp::PowerAnswer {
                    id: user.id.0,
                    group: name.into(),
                    grant: true,
                },
                None,
            )
            .await;
            assert!(
                matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
                "{r:?}"
            );
            assert!(groups_of(&state, "dee").await.contains(&name.to_string()));
        }
    }

    /// The claim is the one door from nobody to somebody: however an unopened account came
    /// to hold a group, whoever walks through holds no power until an admin says OK.
    #[tokio::test]
    async fn every_order_of_grant_save_claim_and_reclaim_leaves_a_new_opener_with_no_power() {
        #[derive(Clone, Copy, Debug)]
        enum Order {
            /// `plain`, by an admin
            GrantPlain,
            /// `plain` comes to hold something
            Gains,
            /// And no longer does
            Loses,
            /// `power`, by an admin, who is refused it on an account nobody opened
            GrantPower,
            /// `power`, from the shell, which refuses nothing
            ShellPower,
            Claim,
            Reclaim,
        }
        use Order::*;
        #[rustfmt::skip]
        let waits: [(&[Order], &str); 6] = [
            (&[ShellPower], "power"),
            (&[Claim, Reclaim, ShellPower], "power"),
            (&[GrantPlain, Gains], "plain"),
            (&[Claim, GrantPower, Reclaim], "power"),
            (&[Claim, GrantPlain, Reclaim, Gains], "plain"),
            (&[Claim, Reclaim, GrantPlain, Gains], "plain"),
        ];
        #[rustfmt::skip]
        let stays: [(&[Order], &str); 2] = [
            // Nothing to hold
            (&[GrantPlain, Gains, Loses], "plain"),
            // The person opened first: any group's save reaches them
            (&[Claim, GrantPlain, Gains], "plain"),
        ];
        let orders = waits
            .iter()
            .map(|(o, g)| (*o, *g, true))
            .chain(stays.iter().map(|(o, g)| (*o, *g, false)));
        for (order, name, held_back) in orders {
            let (state, _db, subject) = relay(RegistrationMode::Open).await;
            let (mut ann, _, run) = running(&state).await;
            group(&state, "plain", None, &[]).await;
            group(&state, "power", None, &["voipc:kick"]).await;
            members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
            let id = account(&state, "dee").await.id;
            let save = |scopes: &[&str]| AdminOp::GroupSave {
                create: false,
                group: GroupInfo {
                    name: "plain".into(),
                    description: "x".into(),
                    badge: String::new(),
                    scopes: strings(scopes),
                    builtin: false,
                },
            };
            let grant = |group: &str| AdminOp::Grant {
                id: id.0,
                group: group.into(),
            };
            let mut open = None;
            let mut named = false;
            for step in order {
                let r = match step {
                    GrantPlain => Some(op(&mut ann, grant("plain"), None).await),
                    Gains => Some(op(&mut ann, save(&["voipc:kick"]), None).await),
                    Loses => Some(op(&mut ann, save(&[]), None).await),
                    GrantPower => Some(op(&mut ann, grant("power"), None).await),
                    ShellPower => {
                        let relay = relay_of(&state);
                        relay
                            .accounts
                            .grant_role_as_host(&relay.ctx(LO, "test"), id, "power")
                            .await
                            .unwrap();
                        None
                    }
                    Claim => {
                        let names: &[&str] = if named { &[] } else { &["dee"] };
                        let (c, _) = come(&state, &subject, 1001, names).await.unwrap();
                        open = Some(c);
                        named = true;
                        None
                    }
                    Reclaim => {
                        open = None;
                        let user = account(&state, "dee").await;
                        let relay = relay_of(&state);
                        relay.reclaim(&relay.ctx(LO, "test"), &user).await.unwrap();
                        None
                    }
                };
                if let Some(r) = r {
                    assert!(
                        matches!(
                            r,
                            AccountReply::Admin(
                                AdminReply::User { .. } | AdminReply::Groups { .. }
                            )
                        ),
                        "{order:?}, {step:?}: {r:?}"
                    );
                }
            }
            let _new_opener = match open {
                Some(c) => c,
                None => {
                    let names: &[&str] = if named { &[] } else { &["dee"] };
                    come(&state, &subject, 1001, names).await.unwrap().0
                }
            };
            let held = groups_of(&state, "dee").await;
            let rows = waiting(&mut ann).await;
            let wanting = rows.iter().find(|r| r.group == name);
            if held_back {
                assert!(!held.contains(&name.to_string()), "{order:?}: {held:?}");
                let row = wanting.unwrap_or_else(|| panic!("{order:?}: {rows:?}"));
                assert!(row.claimed, "{order:?}: to be answered at once");
                let r = op(
                    &mut ann,
                    AdminOp::PowerAnswer {
                        id: id.0,
                        group: name.into(),
                        grant: true,
                    },
                    None,
                )
                .await;
                assert!(
                    matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
                    "{order:?}: {r:?}"
                );
            } else {
                assert!(held.contains(&name.to_string()), "{order:?}: {held:?}");
                assert!(wanting.is_none(), "{order:?}: {rows:?}");
            }
        }
    }

    /// Reclaiming the only `*` would leave nobody to say OK, and leaving it would hand `*`
    /// to whoever holds that Discord login next.
    #[tokio::test]
    async fn the_last_admin_is_refused_a_reclaim_and_nothing_changes() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let (dee, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        drop(dee);
        let user = account(&state, "dee").await;
        let them = account(&state, "ann").await.id;
        let relay = relay_of(&state);
        let ctx = relay.ctx(LO, "test");
        relay
            .accounts
            .grant_role_as_host(&ctx, user.id, "admin")
            .await
            .unwrap();
        relay
            .accounts
            .grant_role_as_host(&ctx, user.id, "moderator")
            .await
            .unwrap();
        relay
            .accounts
            .revoke_role_as_host(&ctx, them, "admin")
            .await
            .unwrap();
        let waits = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_power_waiting";

        let err = relay.reclaim(&ctx, &user).await.unwrap_err();
        assert!(
            err.contains("admin holds the last admin group here"),
            "{err}"
        );
        assert!(err.contains("give it to another account first"), "{err}");
        assert!(relay.identity(user.id).await.unwrap().is_some());
        assert!(!relay.vault(user.id).await.unwrap().is_empty());
        let held = groups_of(&state, "dee").await;
        assert!(held.contains(&"admin".to_string()), "{held:?}");
        assert!(held.contains(&"moderator".to_string()), "{held:?}");
        assert_eq!(count(&state, waits).await, 0);

        // The control: with a second `*` it goes through, and both wait
        relay
            .accounts
            .grant_role_as_host(&ctx, them, "admin")
            .await
            .unwrap();
        relay.reclaim(&ctx, &user).await.unwrap();
        assert!(relay.identity(user.id).await.unwrap().is_none());
        let held = groups_of(&state, "dee").await;
        assert!(!held.contains(&"admin".to_string()), "{held:?}");
        assert!(!held.contains(&"moderator".to_string()), "{held:?}");
        assert_eq!(count(&state, waits).await, 2);
    }

    /// Only the shell can do this: `*` given to an account nobody opened, and no other. The
    /// claim is refused, and the log says what to do; nothing of it is left behind.
    #[tokio::test]
    async fn a_claim_meeting_the_last_admin_is_refused_and_nothing_changes() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let user = account(&state, "dee").await;
        let them = account(&state, "ann").await.id;
        let relay = relay_of(&state);
        let ctx = relay.ctx(LO, "test");
        relay
            .accounts
            .grant_role_as_host(&ctx, user.id, "admin")
            .await
            .unwrap();
        relay
            .accounts
            .revoke_role_as_host(&ctx, them, "admin")
            .await
            .unwrap();
        let waits = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_power_waiting";

        assert!(come(&state, &subject, 1001, &["dee"]).await.is_err());
        assert!(relay.identity(user.id).await.unwrap().is_none());
        assert!(relay.vault(user.id).await.unwrap().is_empty());
        assert!(relay.placeholder_open(user.id).await.unwrap());
        let held = groups_of(&state, "dee").await;
        assert!(held.contains(&"admin".to_string()), "{held:?}");
        assert_eq!(count(&state, waits).await, 0);

        // The control: with another `*` the claim goes through, and `*` waits for an OK
        relay
            .accounts
            .grant_role_as_host(&ctx, them, "admin")
            .await
            .unwrap();
        let (_dee, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        let held = groups_of(&state, "dee").await;
        assert!(!held.contains(&"admin".to_string()), "{held:?}");
        assert_eq!(count(&state, waits).await, 1);
    }

    // ── Claiming ──

    #[tokio::test]
    async fn the_first_sign_in_may_rename_and_only_a_placeholder_is_asked() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "Dee.Dee", &[])]).await;
        let (asked, _, suggestion, problem) = at_the_name(&state, &subject, 1001).await;
        assert_eq!(suggestion, "dee_dee", "what the import called them");
        assert_eq!(problem, "");
        drop(asked);
        // The real thing, with a new name, through the client's machine
        let (_c, signed) = come(&state, &subject, 1001, &["deeper"]).await.unwrap();
        assert_eq!(signed.name, "deeper");
        let user = account(&state, "deeper").await;
        assert!(relay_of(&state)
            .store()
            .user_by_username("dee_dee")
            .await
            .unwrap()
            .is_none());
        assert_eq!(relay_of(&state).placeholder_id(1001), user.id);
        // A later sign-in is asked no such thing
        let again = sign_in_again(&state, &subject, 1001).await;
        assert!(again.is_ok(), "{:?}", again.err());

        // Nor is someone making a new account asked twice: `names` runs out on a second
        let (_c, s) = come(&state, &subject, 7007, &["newcomer"]).await.unwrap();
        assert_eq!(s.name, "newcomer");
    }

    /// A later sign-in, by hand: no name step comes before the keys.
    async fn sign_in_again(
        state: &Arc<ServerState>,
        subject: &Mutex<String>,
        dc_id: u64,
    ) -> Result<(), String> {
        *subject.lock().unwrap() = dc_id.to_string();
        let (url, code, ticket) = open_page(state).await;
        browser(state, &url, &code).await;
        let first = provider_ask(
            AccountStart::ProviderResume { ticket },
            PROTOCOL_VERSION,
            APP_VERSION,
        );
        let mut c = open_raw(state, &first).await;
        match c.next().await {
            Some(ServerMessage::AuthStep(AuthStep::ProviderSigned { claim: false, .. })) => Ok(()),
            other => Err(format!("{other:?}")),
        }
    }

    #[tokio::test]
    async fn a_rename_keeps_the_rules() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let (mut c, mut m, _, _) = at_the_name(&state, &subject, 1001).await;
        let ClientMessage::AuthContinue(AuthContinue::ProviderSignup { altcha, ts, .. }) =
            m.provider_signup("deeper").unwrap()
        else {
            unreachable!()
        };
        // Taken, reserved, the wrong shape: each says so, and asks again
        for (name, says) in [("ann", "taken"), ("adm1n", "reserved"), ("a b", "Only a-z")] {
            c.send(&ClientMessage::AuthContinue(AuthContinue::ProviderSignup {
                name: name.into(),
                altcha: altcha.clone(),
                ts: ts.clone(),
            }))
            .await;
            let Some(ServerMessage::AuthStep(AuthStep::ProviderSignup {
                suggestion,
                problem,
                ..
            })) = c.next().await
            else {
                panic!("{name} was not refused")
            };
            assert_eq!(suggestion, "dee");
            assert!(problem.contains(says), "{name}: {problem}");
        }
        // The fourth try goes through. No puzzle is checked: this spends no sign-up
        c.send(&ClientMessage::AuthContinue(AuthContinue::ProviderSignup {
            name: "deeper".into(),
            altcha: String::new(),
            ts: String::new(),
        }))
        .await;
        assert!(matches!(
            c.next().await,
            Some(ServerMessage::AuthStep(AuthStep::ProviderSigned { claim: true, ref name, .. })) if name == "deeper"
        ));
        let log = relay_of(&state)
            .store()
            .audit_of(account(&state, "deeper").await.id, 10)
            .await
            .unwrap();
        assert!(log.iter().any(|e| e.event == "rename"), "{}", log.len());
    }

    /// The case that bricks an account: a vault bound to a name that is not its name.
    #[tokio::test]
    async fn a_claim_after_a_rename_elsewhere_is_refused() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        // One device has the old name in its vault, and sits at "First time here"
        let (mut a, mut ma, _, _) = at_the_name(&state, &subject, 1001).await;
        a.send(&ma.provider_signup("dee").unwrap()).await;
        let msg = a.next().await.unwrap();
        ma.on_message(&msg).unwrap();
        // Another renames
        let (mut b, mut mb, _, _) = at_the_name(&state, &subject, 1001).await;
        b.send(&mb.provider_signup("deeper").unwrap()).await;
        let msg = b.next().await.unwrap();
        mb.on_message(&msg).unwrap();

        ma.provider_claim_key().unwrap();
        let Step::Send(claim) = ma.provider_claim().unwrap().remove(0) else {
            panic!("no claim")
        };
        a.send(&claim).await;
        let Some(ServerMessage::AuthError { reason }) = a.next().await else {
            panic!("a vault under the old name went through")
        };
        assert!(reason.contains("name changed"), "{reason}");
        let user = account(&state, "deeper").await;
        assert!(
            relay_of(&state).vault(user.id).await.unwrap().is_empty(),
            "not stored"
        );
        assert!(relay_of(&state).identity(user.id).await.unwrap().is_none());

        // The control: under the name it has, it goes through, and opens with its key
        let key = mb.provider_claim_key().unwrap();
        let steps = mb.provider_claim().unwrap();
        for s in steps {
            match s {
                Step::Send(out) => b.send(&out).await,
                Step::Keys => {
                    let ik = mb.identity().unwrap().public_key().serialize().to_vec();
                    let bundle = PreKeyBundleData {
                        identity_key: ik,
                        ..bundle()
                    };
                    b.send(&mb.keys(bundle)).await;
                }
                _ => {}
            }
        }
        b.expect("in", |m| {
            matches!(
                m,
                ServerMessage::Authenticated {
                    account: Some(_),
                    ..
                }
            )
        })
        .await;
        let key = voipc_crypto::account::recovery_parse(&key).unwrap();
        drop(b);
        tokio::time::sleep(Duration::from_millis(100)).await;
        *subject.lock().unwrap() = "1001".into();
        let (url, code, ticket) = open_page(&state).await;
        browser(&state, &url, &code).await;
        let (_c, again) = sign_in(&state, ticket, Choice::Recovery(key))
            .await
            .unwrap();
        assert_eq!(again.name, "deeper");
    }

    #[tokio::test]
    async fn no_rename_once_opened() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let (mut a, mut ma, _, _) = at_the_name(&state, &subject, 1001).await;
        let (_b, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        a.send(&ma.provider_signup("deeper").unwrap()).await;
        let Some(ServerMessage::AuthError { reason }) = a.next().await else {
            panic!("renamed something opened")
        };
        assert!(reason.contains("opened just now"), "{reason}");
        account(&state, "dee").await;
    }

    #[tokio::test]
    async fn a_reclaimed_placeholder_keeps_its_name_and_is_not_swept() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let (c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        drop(c);
        let relay = relay_of(&state);
        let user = account(&state, "dee").await;
        relay.reclaim(&relay.ctx(LO, "test"), &user).await.unwrap();
        sql(
            &state,
            &format!(
                "UPDATE voipc_placeholders SET imported_at = imported_at - {}",
                100 * DAY
            ),
        )
        .await;
        assert_eq!(crate::accounts::placeholder::sweep(relay).await.unwrap(), 0);
        account(&state, "dee").await;
        // `names` is empty: being asked would end this
        let (_c, signed) = come(&state, &subject, 1001, &[]).await.unwrap();
        assert_eq!(signed.name, "dee");
    }

    #[tokio::test]
    async fn a_claim_sets_claimed_with_the_identity() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let claimed =
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders WHERE claimed_at IS NOT NULL";
        assert_eq!(count(&state, claimed).await, 0);
        let (_c, signed) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        assert_eq!(count(&state, claimed).await, 1);
        let relay = relay_of(&state);
        let id = account(&state, "dee").await.id;
        assert_eq!(
            relay.identity(id).await.unwrap().unwrap(),
            signed.identity.public_key().serialize().to_vec()
        );
        assert!(!relay.placeholder_open(id).await.unwrap());
    }

    #[tokio::test]
    async fn a_banned_row_cannot_sign_in_link_or_sign_up() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let done = bans(&mut ann, run, &[1001]).await;
        assert_eq!(done, (1, 0, vec![]));
        let banned = account(&state, "dc-1001").await;
        assert_eq!(banned.status, l4f_accounts::model::UserStatus::Disabled);
        let refused = come(&state, &subject, 1001, &["evader"])
            .await
            .err()
            .unwrap();
        assert_eq!(refused, "That account cannot sign in here.");
        assert!(relay_of(&state)
            .store()
            .user_by_username("evader")
            .await
            .unwrap()
            .is_none());

        // Linking it to an account they make otherwise: refused
        let (mut c, _, _) = register_with(&state, "evader").await;
        password_again(&mut c, &state, "evader").await;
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
        browser(&state, &url, &code).await;
        let ServerMessage::Account(AccountReply::Error { reason, .. }) =
            c.expect("refused", |m| reply(m).is_some()).await
        else {
            panic!("linked a banned Discord account")
        };
        assert!(reason.contains("linked to another account"), "{reason}");
    }

    #[tokio::test]
    async fn a_ban_takes_a_waiting_row_and_never_someone_who_opened_one() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
        let waiting_one = ImportMember {
            shown_as: "Nick".into(),
            ..member(1001, "waits", &[11])
        };
        members(
            &mut ann,
            run,
            vec![waiting_one, member(1002, "opened", &[])],
        )
        .await;
        come(&state, &subject, 1002, &["opened"]).await.unwrap();
        let (_w, wendy, _) = register_with(&state, "wendy").await;
        link_directly(&state, AccountId(wendy.id), "1003").await;
        assert_eq!(waiting(&mut ann).await.len(), 1, "the control");

        let (made, converted, claimed) = bans(&mut ann, run, &[1001, 1002, 1003, 1004]).await;
        assert_eq!((made, converted), (1, 1));
        assert_eq!(claimed, ["opened", "wendy"]);
        let waits = account(&state, "dc-1001").await;
        assert_eq!(waits.status, l4f_accounts::model::UserStatus::Disabled);
        assert_eq!(
            relay_of(&state).profiles(&[waits.id.0]).await.unwrap()[0].name,
            None
        );
        assert!(
            waiting(&mut ann).await.is_empty(),
            "a banned row waits for nothing"
        );
        for name in ["opened", "wendy"] {
            let u = account(&state, name).await;
            assert_eq!(u.status, l4f_accounts::model::UserStatus::Active, "{name}");
        }
        // A second run changes nothing, and squats on no name
        let again = bans(&mut ann, run, &[1001, 1004]).await;
        assert_eq!(again, (0, 0, vec![]));
        assert_eq!(
            account(&state, "dc-1004").await.status,
            l4f_accounts::model::UserStatus::Disabled
        );

        // A member list naming a banned row changes nothing either
        let done = members(&mut ann, run, vec![member(1004, "back", &[11])]).await;
        assert_eq!(done.failed, ["back"]);
        assert!(!groups_of(&state, "dc-1004")
            .await
            .contains(&"mods".to_string()));
    }

    /// W2-23: a run stopped between marking a waiting row banned and renaming it. The
    /// next run saw it banned and skipped the rename, so it squatted on the real name.
    #[tokio::test]
    async fn a_ban_stopped_before_its_rename_is_renamed_by_the_next_run() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let waiting_one = ImportMember {
            shown_as: "Nick".into(),
            ..member(1001, "waits", &[])
        };
        members(&mut ann, run, vec![waiting_one]).await;
        let id = account(&state, "waits").await.id;
        // Where it stopped: marked, and nothing after
        sql(
            &state,
            "UPDATE voipc_placeholders SET banned = TRUE WHERE dc_id = 1001",
        )
        .await;
        let (made, converted, _) = bans(&mut ann, run, &[1001]).await;
        assert_eq!((made, converted), (0, 0), "marked already");
        let user = account(&state, "dc-1001").await;
        assert_eq!(user.id, id);
        assert_eq!(
            relay_of(&state).profiles(&[id.0]).await.unwrap()[0].name,
            None,
            "and the nickname gone"
        );
        assert!(relay_of(&state)
            .store()
            .user_by_username("waits")
            .await
            .unwrap()
            .is_none());
        // Named, it is left alone from then on
        assert_eq!(bans(&mut ann, run, &[1001]).await, (0, 0, vec![]));
        assert_eq!(account(&state, "dc-1001").await.id, id);
    }

    #[tokio::test]
    async fn a_lifted_ban_stays_lifted_and_someones_own_exit_does_not_stop_one() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let exclude = |id: u64, own: bool| {
            format!(
                "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) VALUES ({id}, {}, {}, 1)",
                own as i32, own as i32
            )
        };
        sql(&state, &exclude(1001, false)).await;
        sql(&state, &exclude(1002, true)).await;
        let (made, _, _) = bans(&mut ann, run, &[1001, 1002]).await;
        assert_eq!(made, 1);
        assert!(relay_of(&state)
            .store()
            .user_by_username("dc-1001")
            .await
            .unwrap()
            .is_none());
        account(&state, "dc-1002").await;
    }

    #[tokio::test]
    async fn whoever_is_left_out_gets_no_account_and_their_neighbour_does() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        sql(
            &state,
            "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) VALUES (1001, 0, 0, 1), (1002, 1, 1, 1)",
        )
        .await;
        let done = members(
            &mut ann,
            run,
            vec![
                member(1001, "held", &[]),
                member(1002, "out", &[]),
                member(1003, "neighbour", &[]),
            ],
        )
        .await;
        assert_eq!((done.left_out, done.made), (2, 1), "{done:?}");
        for name in ["held", "out"] {
            assert!(relay_of(&state)
                .store()
                .user_by_username(name)
                .await
                .unwrap()
                .is_none());
        }
        account(&state, "neighbour").await;
    }

    // ── The wait ──

    async fn with_wait(mins: u32) -> (Arc<ServerState>, TempDb, Arc<Mutex<String>>) {
        relay_then(RegistrationMode::Open, |_, s| {
            s.new_member_wait_mins = mins;
        })
        .await
    }

    fn is_held(state: &ServerState, name: &str) -> bool {
        let sid = *state.username_to_session.get(name).unwrap();
        let s = state.sessions.get(&sid).unwrap();
        s.silence.voice() && s.silence.text() && s.silence.direct()
    }

    fn joined(dc_id: u64, name: &str, ago: i64, roles: &[u64]) -> ImportMember {
        ImportMember {
            joined_at: l4f_accounts::util::now() - ago,
            ..member(dc_id, name, roles)
        }
    }

    #[tokio::test]
    async fn a_long_standing_member_does_not_wait() {
        let (state, _db, subject) = with_wait(7 * 24 * 60).await;
        let (mut ann, _, run) = running(&state).await;
        members(
            &mut ann,
            run,
            vec![
                joined(1001, "old", 3650 * DAY, &[]),
                joined(1002, "new", DAY, &[]),
            ],
        )
        .await;
        let (mut o, _) = come(&state, &subject, 1001, &["old"]).await.unwrap();
        settled(&mut o).await;
        assert!(!is_held(&state, "old"), "years in the Discord: served");
        // The control: the same row, joined a day before the import
        let (mut n, _) = come(&state, &subject, 1002, &["new"]).await.unwrap();
        settled(&mut n).await;
        assert!(is_held(&state, "new"));
    }

    #[tokio::test]
    async fn an_old_row_does_not_exempt_whoever_claims_it() {
        let (state, _db, subject) = with_wait(7 * 24 * 60).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![joined(1001, "dee", 31 * DAY, &[])]).await;
        // The row is 30 days old, the person joined a day before it was made
        sql(
            &state,
            &format!(
                "UPDATE voipc_placeholders SET imported_at = imported_at - {}",
                30 * DAY
            ),
        )
        .await;
        sql(
            &state,
            &format!(
                "UPDATE acct_users SET created_at = created_at - {} WHERE username = 'dee'",
                30 * DAY
            ),
        )
        .await;
        let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        settled(&mut c).await;
        assert!(is_held(&state, "dee"), "from the claim, not from the row");
    }

    #[tokio::test]
    async fn an_autorole_does_not_exempt_and_a_group_given_here_does() {
        let (state, _db, subject) = with_wait(60).await;
        let (mut ann, _, run) = running(&state).await;
        group(&state, "crew", None, &[]).await;
        roles(&mut ann, run, vec![role(11, "Newcomers", 0)]).await;
        members(&mut ann, run, vec![joined(1001, "dee", 60, &[11])]).await;
        let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        settled(&mut c).await;
        let id = account(&state, "dee").await.id.0;
        let sid = *state.account_sessions.get(&id).unwrap();
        {
            let s = state.sessions.get(&sid).unwrap();
            let groups = &s.account.as_ref().unwrap().standing.groups;
            assert!(groups.contains(&"newcomers".to_string()), "{groups:?}");
        }
        assert!(is_held(&state, "dee"), "any bot gives that one");
        give(&state, id, "crew", true).await;
        settled(&mut c).await;
        assert!(!is_held(&state, "dee"), "somebody here chose them");
    }

    #[tokio::test]
    async fn a_group_deleted_and_made_anew_lifts_the_wait_again() {
        let (state, _db, _) = with_wait(60).await;
        let (mut ann, _, run) = running(&state).await;
        roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
        let relay = relay_of(&state);
        assert!(relay.imported_groups.contains_key("crew"));
        let r = op(
            &mut ann,
            AdminOp::GroupDelete {
                name: "crew".into(),
            },
            None,
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
            "{r:?}"
        );
        assert!(
            !relay.imported_groups.contains_key("crew"),
            "no longer from the move"
        );
    }

    #[tokio::test]
    async fn a_granted_twin_exempts() {
        let (state, _db, subject) = with_wait(60).await;
        let (mut ann, _, run) = running(&state).await;
        roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
        members(&mut ann, run, vec![joined(1001, "dee", 60, &[11])]).await;
        let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        settled(&mut c).await;
        assert!(is_held(&state, "dee"));
        totp_on(&mut c).await;
        let id = account(&state, "dee").await.id.0;
        let r = op(
            &mut ann,
            AdminOp::PowerAnswer {
                id,
                group: "mods-power".into(),
                grant: true,
            },
            None,
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
            "{r:?}"
        );
        settled(&mut c).await;
        assert!(!is_held(&state, "dee"), "the owner said OK");
    }

    #[tokio::test]
    async fn a_reclaimed_placeholder_waits_from_the_new_claim() {
        let (state, _db, subject) = with_wait(60).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![joined(1001, "dee", 3650 * DAY, &[])]).await;
        let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        settled(&mut c).await;
        assert!(!is_held(&state, "dee"), "the control: served, on Discord");
        drop(c);
        let relay = relay_of(&state);
        let user = account(&state, "dee").await;
        relay.reclaim(&relay.ctx(LO, "test"), &user).await.unwrap();
        let (mut again, _) = come(&state, &subject, 1001, &[]).await.unwrap();
        settled(&mut again).await;
        assert!(is_held(&state, "dee"), "the next may be someone else");
    }

    #[tokio::test]
    async fn wait_off_reads_nothing() {
        let (state, _db, subject) = with_wait(0).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![joined(1001, "dee", 60, &[])]).await;
        let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        settled(&mut c).await;
        let id = account(&state, "dee").await.id.0;
        let sid = *state.account_sessions.get(&id).unwrap();
        let s = state.sessions.get(&sid).unwrap();
        assert_eq!(s.account.as_ref().unwrap().wait_from, None);
        assert!(!s.silence.voice());
    }

    #[tokio::test]
    async fn ordinary_accounts_still_count_from_created_at() {
        let (state, _db, _) = with_wait(60).await;
        let (mut w, wi) = register(&state, "wendy").await;
        settled(&mut w).await;
        assert!(is_held(&state, "wendy"));
        let sid = *state.account_sessions.get(&wi.id).unwrap();
        let s = state.sessions.get(&sid).unwrap();
        assert_eq!(
            s.account.as_ref().unwrap().wait_from,
            None,
            "the move does not know them"
        );
    }

    /// A failed read says so: it never quietly counts from `created_at`, which would
    /// free a row imported long ago.
    #[tokio::test]
    async fn a_failed_read_of_the_wait_refuses_the_sign_in() {
        let (state, _db, subject) = with_wait(60).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![joined(1001, "dee", 60, &[])]).await;
        let (c, signed) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        let key = voipc_crypto::account::recovery_parse(signed.recovery.as_ref().unwrap()).unwrap();
        drop(c);
        tokio::time::sleep(Duration::from_millis(100)).await;
        sql(&state, "ALTER TABLE voipc_placeholders RENAME TO gone").await;
        let (url, code, ticket) = open_page(&state).await;
        browser(&state, &url, &code).await;
        let refused = sign_in(&state, ticket, Choice::Recovery(key)).await;
        sql(&state, "ALTER TABLE gone RENAME TO voipc_placeholders").await;
        assert!(
            refused.err().unwrap().contains("Something went wrong"),
            "signed in with no idea of their wait"
        );
        // The control: with the table back, the same key gets in
        let (url, code, ticket) = open_page(&state).await;
        browser(&state, &url, &code).await;
        let (mut c, _) = sign_in(&state, ticket, Choice::Recovery(key))
            .await
            .unwrap();
        settled(&mut c).await;
        assert!(is_held(&state, "dee"));
    }

    // ── Reset ──

    async fn reset_ask(
        state: &Arc<ServerState>,
        name: &str,
    ) -> (Client, Vec<VaultBlob>, bool, [u8; 16]) {
        let mut c = open_account(state, name, AccountStart::Reset).await;
        let Some(ServerMessage::AuthStep(AuthStep::ResetChallenge {
            blobs,
            second_factor,
            relay_id,
            challenge,
        })) = c.next().await
        else {
            panic!("no challenge for {name}")
        };
        assert_eq!(challenge.len(), 32);
        (c, blobs, second_factor, relay_id)
    }

    #[tokio::test]
    async fn reset_says_the_same_of_an_unopened_account_and_an_opened_one() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(
            &mut ann,
            run,
            vec![member(1001, "waits", &[]), member(1002, "opened", &[])],
        )
        .await;
        bans(&mut ann, run, &[1003]).await;
        come(&state, &subject, 1002, &["opened"]).await.unwrap();

        let (_a, real, real_second, real_relay) = reset_ask(&state, "opened").await;
        for name in ["waits", "dc-1003"] {
            let (_b, decoy, second, relay_id) = reset_ask(&state, name).await;
            assert_eq!(decoy.len(), real.len());
            for (d, r) in decoy.iter().zip(&real) {
                assert_eq!(d.k, r.k, "same keys, in the same order");
                assert_eq!(d.v.len(), r.v.len(), "{}", d.k);
                assert_eq!(d.v[0], r.v[0], "{}", d.k);
                assert_eq!(d.version, r.version, "{}", d.k);
            }
            assert_eq!((second, relay_id), (real_second, real_relay));
            let (item, slot) = (&decoy[0].v, &decoy[1].v);
            assert_eq!(slot[33..41], item[1..9], "one data key, as in a real vault");
            // ... and the real one's says that test is the right one
            assert_eq!(real[1].v[33..41], real[0].v[1..9]);
        }
    }

    #[tokio::test]
    async fn the_decoy_is_stable_across_asks_and_a_restart() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(
            &mut ann,
            run,
            vec![member(1001, "waits", &[]), member(1002, "other", &[])],
        )
        .await;
        let (_a, first, _, _) = reset_ask(&state, "waits").await;
        let (_b, again, _, _) = reset_ask(&state, "waits").await;
        assert_eq!(
            first.iter().map(|b| &b.v).collect::<Vec<_>>(),
            again.iter().map(|b| &b.v).collect::<Vec<_>>()
        );
        // Another account's says nothing of it
        let (_c, other, _, _) = reset_ask(&state, "other").await;
        assert_ne!(first[1].v, other[1].v);
        // The same after a restart, on the same database
        let mut config = ServerConfig::default();
        config.accounts.mode = AccountsMode::Optional;
        let store = relay_of(&state).store().clone();
        let relay = crate::accounts::Relay::open_with(&config.accounts, store, &[9u8; 32])
            .await
            .unwrap();
        let mut restarted = ServerState::new(
            &config,
            ServerSettings::default(),
            Vec::new(),
            "test-admin-token".into(),
        );
        restarted.accounts = Some(Arc::new(relay));
        let restarted = Arc::new(restarted);
        let (_d, after, _, _) = reset_ask(&restarted, "waits").await;
        assert_eq!(first[0].v, after[0].v);
        assert_eq!(first[1].v, after[1].v);
    }

    fn a_reset_answer() -> ClientMessage {
        ClientMessage::AuthContinue(AuthContinue::ResetBound {
            signature: vec![0; 64],
            key_signature: vec![0; 64],
            login_key: vec![0; 32],
            pass_slot: vec![0; 101],
            totp: None,
            recovery_code: None,
            web: false,
        })
    }

    #[tokio::test]
    async fn any_answer_to_the_decoy_gets_the_wrong_key_text() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(
            &mut ann,
            run,
            vec![member(1001, "waits", &[]), member(1002, "opened", &[])],
        )
        .await;
        come(&state, &subject, 1002, &["opened"]).await.unwrap();
        let says = |c: Option<ServerMessage>| match c {
            Some(ServerMessage::AuthError { reason }) => reason,
            other => panic!("{other:?}"),
        };
        let (mut real, _, _, _) = reset_ask(&state, "opened").await;
        real.send(&a_reset_answer()).await;
        let wrong = says(real.next().await);
        let (mut decoy, _, _, _) = reset_ask(&state, "waits").await;
        decoy.send(&a_reset_answer()).await;
        assert_eq!(says(decoy.next().await), wrong, "the same words");
        // Anything else is not a reset
        let (mut decoy, _, _, _) = reset_ask(&state, "waits").await;
        decoy
            .send(&ClientMessage::AuthContinue(AuthContinue::Secret {
                auth_secret: SECRET.to_vec(),
            }))
            .await;
        assert_ne!(says(decoy.next().await), wrong);
    }

    /// Through the client's machine: any key reads as a wrong one, on both.
    #[tokio::test]
    async fn a_recovery_key_on_the_decoy_is_a_wrong_key_at_the_client() {
        use voipc_crypto::account::recovery_text;
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(
            &mut ann,
            run,
            vec![member(1001, "waits", &[]), member(1002, "opened", &[])],
        )
        .await;
        come(&state, &subject, 1002, &["opened"]).await.unwrap();
        let key = recovery_text(&[3; 32]);
        let real = reset_with(&state, "opened", &key, "a password", None).await;
        let decoy = reset_with(&state, "waits", &key, "a password", None).await;
        assert_eq!(decoy.as_ref().err(), real.as_ref().err());
        assert!(decoy.is_err());
    }

    #[tokio::test]
    async fn a_real_account_still_resets_and_an_unknown_name_still_says_so() {
        use voipc_crypto::account::recovery_text;
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let (c, signed) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        let key = voipc_crypto::account::recovery_parse(signed.recovery.as_ref().unwrap()).unwrap();
        drop(c);
        tokio::time::sleep(Duration::from_millis(100)).await;
        reset_with(
            &state,
            "dee",
            &recovery_text(&key),
            "a brand new password",
            None,
        )
        .await
        .unwrap();
        let mut nobody = open_account(&state, "nobody", AccountStart::Reset).await;
        let Some(ServerMessage::AuthError { reason }) = nobody.next().await else {
            panic!("a challenge for nobody")
        };
        assert_eq!(reason, "No account of that name.");
    }

    // ── Expiry ──

    fn aged(days: i64) -> String {
        format!(
            "UPDATE voipc_placeholders SET imported_at = imported_at - {}",
            days * DAY
        )
    }

    #[tokio::test]
    async fn the_sweep_removes_what_is_past_and_nothing_else() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let rows = vec![
            member(1001, "gone", &[]),
            member(1002, "younger", &[]),
            member(1003, "opened", &[]),
            member(1004, "reclaimed", &[]),
            member(1005, "held", &[]),
        ];
        members(&mut ann, run, rows).await;
        bans(&mut ann, run, &[1006]).await;
        come(&state, &subject, 1003, &["opened"]).await.unwrap();
        let (c, _) = come(&state, &subject, 1004, &["reclaimed"]).await.unwrap();
        drop(c);
        let relay = relay_of(&state);
        relay
            .reclaim(&relay.ctx(LO, "test"), &account(&state, "reclaimed").await)
            .await
            .unwrap();
        let (_w, _) = register(&state, "plain").await;
        // A moderator's ban of someone who never came: the row would cascade
        sql(
            &state,
            &format!(
                "INSERT INTO voipc_bans (id, account, label, reason, by_name, created_at)
                     VALUES (1, x'{}', 'held', '', 'ann', 1)",
                hex::encode(account(&state, "held").await.id.0)
            ),
        )
        .await;
        sql(&state, &aged(91)).await;
        sql(
            &state,
            "UPDATE acct_users SET created_at = 1 WHERE username = 'plain'",
        )
        .await;
        sql(
            &state,
            &format!(
                "UPDATE voipc_placeholders SET imported_at = {} WHERE dc_id = 1002",
                l4f_accounts::util::now() - 89 * DAY
            ),
        )
        .await;
        assert_eq!(crate::accounts::placeholder::sweep(relay).await.unwrap(), 1);
        assert!(relay
            .store()
            .user_by_username("gone")
            .await
            .unwrap()
            .is_none());
        for name in [
            "younger",
            "opened",
            "reclaimed",
            "held",
            "dc-1006",
            "plain",
            "ann",
        ] {
            account(&state, name).await;
        }
        let log = modlog(&mut ann).await;
        assert_eq!(log[0].action, "unclaimed_expired");
        assert_eq!(log[0].actor, "server");
        assert_eq!(log[0].detail, "1 account nobody opened in 90 days");
        // Nothing is left to do, and no row says otherwise
        assert_eq!(crate::accounts::placeholder::sweep(relay).await.unwrap(), 0);
        assert_eq!(
            modlog(&mut ann)
                .await
                .iter()
                .filter(|r| r.action == "unclaimed_expired")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn a_claim_just_before_the_sweep_keeps_the_account() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(
            &mut ann,
            run,
            vec![member(1001, "dee", &[]), member(1002, "other", &[])],
        )
        .await;
        come(&state, &subject, 1001, &["dee"]).await.unwrap();
        let relay = relay_of(&state);
        let dee = account(&state, "dee").await.id;
        assert!(!relay.drop_unclaimed(dee).await.unwrap());
        assert!(relay.store().user_by_id(dee).await.unwrap().is_some());
        // The control: nobody opened this one
        let other = account(&state, "other").await.id;
        assert!(relay.drop_unclaimed(other).await.unwrap());
        assert!(relay.store().user_by_id(other).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_sweep_just_before_a_claim_fails_the_claim_cleanly() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let (mut c, mut m, _, _) = at_the_name(&state, &subject, 1001).await;
        c.send(&m.provider_signup("dee").unwrap()).await;
        let msg = c.next().await.unwrap();
        m.on_message(&msg).unwrap();
        let id = account(&state, "dee").await.id;

        sql(&state, &aged(91)).await;
        assert_eq!(
            crate::accounts::placeholder::sweep(relay_of(&state))
                .await
                .unwrap(),
            1
        );
        m.provider_claim_key().unwrap();
        let Step::Send(claim) = m.provider_claim().unwrap().remove(0) else {
            panic!("no claim")
        };
        c.send(&claim).await;
        let Some(ServerMessage::AuthError { reason }) = c.next().await else {
            panic!("claimed something gone")
        };
        assert!(reason.contains("Something went wrong"), "{reason}");
        assert!(relay_of(&state).vault(id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn zero_means_never() {
        let (state, _db, _) = relay_then(RegistrationMode::Open, |c, _| {
            c.accounts.unclaimed_days = 0;
        })
        .await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        sql(&state, &aged(3650)).await;
        assert_eq!(
            crate::accounts::placeholder::sweep(relay_of(&state))
                .await
                .unwrap(),
            0
        );
        account(&state, "dee").await;
    }

    #[tokio::test]
    async fn a_delta_does_not_restart_the_clock() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        sql(&state, &aged(91)).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        assert_eq!(
            crate::accounts::placeholder::sweep(relay_of(&state))
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn expiry_writes_no_exclusion_and_a_row_per_batch() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        for from in [0u64, 200] {
            let rows = (1..=200)
                .map(|i| member(5000 + from + i, "x", &[]))
                .collect();
            let done = members(&mut ann, run, rows).await;
            assert_eq!(done.made, 200, "{done:?}");
        }
        let rows = (1..=20).map(|i| member(6000 + i, "x", &[])).collect();
        members(&mut ann, run, rows).await;
        sql(&state, &aged(91)).await;
        assert_eq!(
            crate::accounts::placeholder::sweep(relay_of(&state))
                .await
                .unwrap(),
            420
        );
        assert_eq!(
            count(
                &state,
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_excluded"
            )
            .await,
            0,
            "expiry is nobody asking to be left out"
        );
        let log = modlog(&mut ann).await;
        let rows: Vec<&str> = log
            .iter()
            .filter(|r| r.action == "unclaimed_expired")
            .map(|r| r.detail.as_str())
            .collect();
        assert_eq!(
            rows,
            [
                "20 accounts nobody opened in 90 days",
                "200 accounts nobody opened in 90 days",
                "200 accounts nobody opened in 90 days",
            ]
        );
        // A delta makes them again
        let done = members(&mut ann, run, vec![member(5001, "x", &[])]).await;
        assert_eq!(done.made, 1, "{done:?}");
    }

    // ── Leaving ──

    async fn excluded_rows(state: &ServerState) -> i64 {
        count(
            state,
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_excluded WHERE own = 1 AND erase = 1",
        )
        .await
    }

    /// Discord's page again: what an account with neither a password nor codes proves
    /// itself with.
    async fn prove_with_discord(state: &Arc<ServerState>, c: &mut Client) {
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
        browser(state, &url, &code).await;
        let done = c.expect("done", |m| reply(m).is_some()).await;
        assert!(
            matches!(
                done,
                ServerMessage::Account(AccountReply::ProviderDone { link: false, .. })
            ),
            "{done:?}"
        );
    }

    /// `password`: the account `register_with` made under that name, which proves
    /// its password again first.
    async fn delete_own(c: &mut Client, password: Option<(&Arc<ServerState>, &str)>) {
        if let Some((state, name)) = password {
            password_again(c, state, name).await;
        }
        c.send(&ClientMessage::Account(AccountRequest::DeleteAccount {
            secret: Vec::new(),
            totp: None,
            recovery_code: None,
        }))
        .await;
        let msg = c.expect("deleted", |m| reply(m).is_some()).await;
        assert!(
            matches!(msg, ServerMessage::Account(AccountReply::AccountDeleted)),
            "{msg:?}"
        );
    }

    #[tokio::test]
    async fn deleting_ones_account_stops_the_next_import() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        assert_eq!(excluded_rows(&state).await, 0);
        let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        prove_with_discord(&state, &mut c).await;
        delete_own(&mut c, None).await;
        assert_eq!(excluded_rows(&state).await, 1);
        let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        assert_eq!((done.left_out, done.made), (1, 0), "{done:?}");
        assert!(relay_of(&state)
            .store()
            .user_by_username("dee")
            .await
            .unwrap()
            .is_none());
    }

    /// They took Discord off, so only the move's table names it; or they linked it after
    /// the import, so only the credential does. Each brief read one of the two.
    #[tokio::test]
    async fn unlinking_then_deleting_still_stops_the_next_import() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        prove_with_discord(&state, &mut c).await;
        sql(
            &state,
            "DELETE FROM acct_credentials WHERE kind = 'oauth:discord'",
        )
        .await;
        delete_own(&mut c, None).await;
        assert_eq!(excluded_rows(&state).await, 1);
        let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        assert_eq!((done.left_out, done.made), (1, 0), "{done:?}");

        // Never imported, and linked here: an ex-member's rows are theirs too
        let (mut w, _, _) = register_with(&state, "wendy").await;
        let wid = account(&state, "wendy").await.id;
        link_directly(&state, wid, "2002").await;
        delete_own(&mut w, Some((&state, "wendy"))).await;
        assert_eq!(excluded_rows(&state).await, 2);
        let done = members(&mut ann, run, vec![member(2002, "wendy", &[])]).await;
        assert_eq!((done.left_out, done.made), (1, 0), "{done:?}");
    }

    /// W1-34: linked here, then unlinked, then deleted: the account's Discord id was
    /// forgotten at the unlink, and the delete took none of their imported posts.
    #[tokio::test]
    async fn linking_unlinking_then_deleting_still_takes_their_posts() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut w, _, _) = register_with(&state, "wendy").await;
        let wid = account(&state, "wendy").await.id;
        link_directly(&state, wid, "2002").await;
        password_again(&mut w, &state, "wendy").await;
        w.send(&ClientMessage::Account(AccountRequest::ProviderUnlink {
            kind: ProviderKind::Discord,
            secret: None,
            totp: None,
            recovery_code: None,
        }))
        .await;
        let r = w.expect("unlinked", |m| reply(m).is_some()).await;
        assert!(
            matches!(
                r,
                ServerMessage::Account(AccountReply::ProviderUnlinked { .. })
            ),
            "{r:?}"
        );
        assert_eq!(excluded_rows(&state).await, 0, "nothing yet: they are here");
        // Kept in the open: their export names it
        let exported = state
            .accounts
            .as_ref()
            .unwrap()
            .accounts
            .export(wid)
            .await
            .unwrap()
            .to_string();
        assert!(
            exported.contains(r#""discord_unlinked":["2002"]"#),
            "{exported}"
        );
        delete_own(&mut w, Some((&state, "wendy"))).await;
        assert_eq!(excluded_rows(&state).await, 1);
        assert_eq!(
            count(
                &state,
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_excluded \
                     WHERE dc_id = 2002 AND own = TRUE AND erase = TRUE"
            )
            .await,
            1
        );
        assert_eq!(
            count(
                &state,
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_dc_unlinked"
            )
            .await,
            0,
            "it went with the account"
        );
    }

    /// W1-31: a ban lifted for someone who deleted their own account stays lifted: the
    /// next run made their banned row anew.
    #[tokio::test]
    async fn a_ban_lifted_on_someone_who_left_by_themselves_stays_lifted() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        prove_with_discord(&state, &mut c).await;
        delete_own(&mut c, None).await;
        // Banned on Discord too: a run makes their banned row
        let (made, _, _) = bans(&mut ann, run, &[1001]).await;
        assert_eq!(made, 1);
        let relay = state.accounts.as_ref().unwrap();
        assert!(relay
            .store()
            .user_by_username("dc-1001")
            .await
            .unwrap()
            .is_some());
        // The owner lifts it: the row goes, and no later run makes it
        let r = left_out(&mut ann, "1001", true, false).await;
        assert_eq!(
            excluded_ids(&r),
            [("1001".to_string(), true, true)],
            "still their own exit, and their posts stay gone"
        );
        assert!(relay
            .store()
            .user_by_username("dc-1001")
            .await
            .unwrap()
            .is_none());
        let (made, _, _) = bans(&mut ann, run, &[1001]).await;
        assert_eq!(made, 0, "lifted for good");
        assert!(relay
            .store()
            .user_by_username("dc-1001")
            .await
            .unwrap()
            .is_none());
        // Leaving them out again changes nothing of that
        left_out(&mut ann, "1001", true, true).await;
        assert_eq!(bans(&mut ann, run, &[1001]).await.0, 0);
        // The control: someone else's own exit, not lifted, is banned again
        let (mut e, _) = {
            members(&mut ann, run, vec![member(1002, "eve", &[])]).await;
            come(&state, &subject, 1002, &["eve"]).await.unwrap()
        };
        prove_with_discord(&state, &mut e).await;
        delete_own(&mut e, None).await;
        assert_eq!(bans(&mut ann, run, &[1002]).await.0, 1);
    }

    #[tokio::test]
    async fn someone_else_deleted_says_nothing_of_a_discord_id() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut w, _, _) = register_with(&state, "wendy").await;
        delete_own(&mut w, Some((&state, "wendy"))).await;
        assert_eq!(
            excluded_rows(&state).await,
            0,
            "no Discord, nothing to keep out"
        );
    }

    // ── Channels, categories, emotes ──

    fn a_channel(dc_id: u64, name: &str) -> ImportChannel {
        ImportChannel {
            dc_id,
            name: name.into(),
            description: String::new(),
            text: true,
            category: None,
            max_users: 0,
            slow_mode_secs: 0,
            nsfw: false,
            announce: false,
            screen_share: true,
            see: ImportGate::Open,
            speak: ImportGate::Open,
        }
    }

    fn a_category(dc_id: u64, name: &str) -> ImportCategory {
        ImportCategory {
            dc_id,
            name: name.into(),
        }
    }

    fn refused_rows(r: AccountReply) -> Vec<(u64, String)> {
        match r {
            AccountReply::Admin(AdminReply::ImportChannelsDone { refused }) => refused,
            other => panic!("{other:?}"),
        }
    }

    async fn channels(c: &mut Client, run: i64, rows: Vec<ImportChannel>) -> Vec<(u64, String)> {
        refused_rows(op(c, AdminOp::ImportChannels { run, rows }, None).await)
    }

    async fn categories(c: &mut Client, run: i64, rows: Vec<ImportCategory>) -> Vec<(u64, String)> {
        refused_rows(op(c, AdminOp::ImportCategories { run, rows }, None).await)
    }

    /// The live channel made from this Discord id.
    async fn live(
        state: &ServerState,
        dc_id: u64,
    ) -> Option<(ChannelId, ChannelInfo, ChannelGate, bool)> {
        let key = format!("c:dc-{dc_id}");
        state
            .channels
            .read()
            .await
            .values()
            .find(|c| c.gate_key == key)
            .map(|c| (c.info.channel_id, c.info.clone(), c.gate.clone(), c.kept))
    }

    async fn gate_of(state: &ServerState, dc_id: u64) -> ChannelGate {
        live(state, dc_id).await.unwrap().2
    }

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn sid_of(state: &ServerState, account: [u8; 16]) -> SessionId {
        *state.account_sessions.get(&account).unwrap()
    }

    async fn is_private(state: &ServerState, dc_id: u64) -> bool {
        let q = format!(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_channels \
                 WHERE conv = 'c:dc-{dc_id}' AND archive_private = TRUE"
        );
        count(state, &q).await == 1
    }

    /// All this connection has heard, up to now.
    async fn heard(c: &mut Client) -> Vec<ServerMessage> {
        let stamp: u64 = rand::random();
        c.send(&ClientMessage::Ping { timestamp: stamp }).await;
        let mut all = Vec::new();
        loop {
            let msg = c.next().await.expect("the connection stays");
            if matches!(msg, ServerMessage::Pong { timestamp } if timestamp == stamp) {
                return all;
            }
            all.push(msg);
        }
    }

    fn told_of(all: &[ServerMessage]) -> Vec<String> {
        all.iter()
            .filter_map(|m| match m {
                ServerMessage::ChannelCreated { channel } => Some(channel.name.clone()),
                _ => None,
            })
            .collect()
    }

    fn layouts_in(all: &[ServerMessage]) -> usize {
        all.iter()
            .filter(|m| matches!(m, ServerMessage::ChannelLayout { .. }))
            .count()
    }

    fn save_op(id: Option<u32>, name: &str, text: bool, gate: Option<ChannelGate>) -> AdminOp {
        AdminOp::ChannelSave {
            id,
            name: name.into(),
            description: String::new(),
            text,
            auto_join: false,
            category: None,
            gate,
        }
    }

    fn saved(r: &AccountReply) {
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ChannelDone { .. })),
            "{r:?}"
        );
    }

    async fn cursors_after(c: &mut Client, after: u64) -> (Vec<(u64, u64)>, bool) {
        match op(c, AdminOp::ImportCursors { after }, None).await {
            AccountReply::Admin(AdminReply::ImportCursors { rows, more }) => (rows, more),
            other => panic!("{other:?}"),
        }
    }

    /// This guild's run under other options, on the step-up the session has.
    async fn begin_under(c: &mut Client, options: ImportOptions) -> i64 {
        let step = AdminOp::ImportBegin {
            guild_id: GUILD.into(),
            options,
            backup_taken: false,
        };
        match op(c, step, None).await {
            AccountReply::Admin(AdminReply::ImportBackingUp { run }) => {
                assert_eq!(begun(c).await.0, run);
                run
            }
            AccountReply::Admin(AdminReply::ImportBegun { run, .. }) => run,
            other => panic!("not begun: {other:?}"),
        }
    }

    #[tokio::test]
    async fn channels_land_in_order_with_their_options() {
        let (state, db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let budget = state.channel_budget.load(Ordering::Relaxed);
        let cats = vec![a_category(501, "  Talk "), a_category(502, "Rooms")];
        assert!(categories(&mut ann, run, cats).await.is_empty());
        let mut lounge = a_channel(601, "lounge");
        lounge.description = "a topic".into();
        lounge.category = Some(501);
        lounge.slow_mode_secs = 30;
        lounge.nsfw = true;
        let mut news = a_channel(602, "news");
        news.announce = true;
        news.category = Some(501);
        let mut room = a_channel(603, "Room");
        room.text = false;
        room.max_users = 5;
        room.screen_share = false;
        // No voice channel can have this: not refused for it, only not carried
        room.announce = true;
        room.category = Some(502);
        let mut stray = a_channel(604, "stray");
        stray.category = Some(999);
        let rows = vec![lounge, news, room, stray];
        assert!(channels(&mut ann, run, rows).await.is_empty());
        assert_eq!(state.channel_budget.load(Ordering::Relaxed), budget + 4);

        let (id, i, gate, kept) = live(&state, 601).await.unwrap();
        assert!(kept, "the app's, so it can be edited and deleted");
        assert_eq!(gate, ChannelGate::default());
        assert_eq!(i.description, "a topic");
        assert_eq!((i.slow_mode_secs, i.nsfw, i.auto_join), (30, true, true));
        assert!(i.text && !i.announce);
        assert_eq!(i.log, "c:dc-601", "a log that outlives its name");
        assert!(live(&state, 602).await.unwrap().1.announce);
        let room = live(&state, 603).await.unwrap().1;
        assert!(!room.text && !room.screen_share && !room.announce);
        assert_eq!(room.max_users, 5);

        let sid = sid_of(&state, account(&state, "ann").await.id.0);
        let ServerMessage::ChannelLayout {
            categories: cats,
            channels: places,
        } = crate::layout::for_session(&state, sid).await
        else {
            unreachable!()
        };
        let names: Vec<&str> = cats.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Talk", "Rooms"], "trimmed, and in order");
        let order: Vec<u32> = places.iter().map(|p| p.channel_id).collect();
        let mut want = Vec::new();
        for dc_id in [601, 602, 603, 604] {
            want.push(live(&state, dc_id).await.unwrap().0);
        }
        assert_eq!(order, want);
        assert_eq!(places[0].channel_id, id);
        assert_eq!(places[0].category, Some(cats[0].id));
        assert_eq!(places[2].category, Some(cats[1].id));
        assert_eq!(places[3].category, None, "a category nobody made");

        // All of it again after a start
        let after = super::super::layouts::restart(&db, Vec::new()).await;
        for dc_id in [601, 602, 603, 604] {
            let (_, i, _, kept) = live(&after, dc_id).await.unwrap();
            assert!(kept, "{}", i.name);
        }
        assert_eq!(live(&after, 601).await.unwrap().1.slow_mode_secs, 30);
        assert_eq!(after.layout.read().await.categories.len(), 2);
    }

    /// Its gate, its row and the ledger's, all or none: a channel left half made could come
    /// back open at the next start, or never be made at all.
    #[tokio::test]
    async fn a_channel_that_cannot_be_kept_is_not_there() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let mut row = a_channel(601, "staff");
        row.see = ImportGate::Closed;
        let budget = state.channel_budget.load(Ordering::Relaxed);
        // The last of its three writes fails
        sql(
            &state,
            "CREATE TRIGGER stop_it BEFORE INSERT ON voipc_import_items \
                 BEGIN SELECT RAISE(ABORT, 'stopped'); END",
        )
        .await;
        let step = AdminOp::ImportChannels {
            run,
            rows: vec![row],
        };
        let r = op(&mut ann, step.clone(), None).await;
        assert!(frame_refusal(&r).contains("could not keep"), "{r:?}");
        assert!(live(&state, 601).await.is_none());
        assert_eq!(state.channel_budget.load(Ordering::Relaxed), budget);
        for table in ["voipc_gates", "voipc_channels"] {
            let q = format!("SELECT CAST(COUNT(*) AS BIGINT) FROM {table}");
            assert_eq!(count(&state, &q).await, 0, "{table}");
        }
        // The control: nothing else stopped it
        sql(&state, "DROP TRIGGER stop_it").await;
        assert!(refused_rows(op(&mut ann, step, None).await).is_empty());
        assert_eq!(gate_of(&state, 601).await.groups, strings(&["admin"]));
        assert_eq!(state.channel_budget.load(Ordering::Relaxed), budget + 1);
    }

    #[tokio::test]
    async fn a_moved_text_channel_asks_to_be_followed_and_a_later_run_leaves_it() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(&mut ann, run, vec![role(12, "Mods", discord::KICK_MEMBERS)]).await;
        let open = || a_channel(601, "open");
        let gated = || {
            let mut gated = a_channel(602, "gated");
            gated.see = ImportGate::Roles(vec![12]);
            gated
        };
        let mut room = a_channel(603, "room");
        room.text = false;
        assert!(channels(&mut ann, run, vec![open(), gated(), room])
            .await
            .is_empty());
        assert!(live(&state, 601).await.unwrap().1.auto_join);
        assert!(
            live(&state, 602).await.unwrap().1.auto_join,
            "a gate says who may, not whether"
        );
        assert!(!live(&state, 603).await.unwrap().1.auto_join, "the control");

        let (id, info, _, _) = live(&state, 601).await.unwrap();
        let reply = op(
            &mut ann,
            AdminOp::ChannelSave {
                id: Some(id),
                name: info.name,
                description: info.description,
                text: true,
                auto_join: false,
                category: None,
                gate: None,
            },
            None,
        )
        .await;
        assert!(matches!(reply, AccountReply::Admin(_)), "{reply:?}");
        assert!(channels(&mut ann, run, vec![open()]).await.is_empty());
        assert!(
            !live(&state, 601).await.unwrap().1.auto_join,
            "an untick stays"
        );
    }

    #[tokio::test]
    async fn a_gate_cannot_name_a_group() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let rows = vec![role(11, "Crew", 0), role(12, "Mods", discord::KICK_MEMBERS)];
        roles(&mut ann, run, rows).await;

        let mut listed = a_channel(601, "listed");
        listed.see = ImportGate::Roles(vec![12, 11, 11, 999]);
        listed.speak = ImportGate::Roles(vec![11]);
        let mut closed = a_channel(602, "closed");
        closed.see = ImportGate::Closed;
        closed.speak = ImportGate::Closed;
        let mut unknown = a_channel(603, "unknown");
        unknown.see = ImportGate::Roles(vec![999]);
        let mut empty = a_channel(604, "empty");
        empty.see = ImportGate::Roles(vec![]);
        let open = a_channel(605, "open");
        let mut muted = a_channel(606, "muted");
        muted.speak = ImportGate::Closed;
        let rows = vec![listed, closed, unknown, empty, open, muted];
        assert!(channels(&mut ann, run, rows).await.is_empty());

        let listed = gate_of(&state, 601).await;
        assert_eq!(
            listed.groups,
            strings(&["crew", "mods"]),
            "each once, and never its -power twin"
        );
        assert_eq!(listed.speakers, strings(&["crew"]));
        for dc_id in [602, 603, 604] {
            assert_eq!(gate_of(&state, dc_id).await.groups, strings(&["admin"]));
            assert!(is_private(&state, dc_id).await, "{dc_id}");
        }
        assert_eq!(gate_of(&state, 602).await.speakers, strings(&["admin"]));
        assert!(is_private(&state, 601).await);
        // The control: what Discord left open comes open, and a list closing speech is no
        // gate on who reads
        assert_eq!(gate_of(&state, 605).await, ChannelGate::default());
        assert!(!is_private(&state, 605).await);
        let muted = gate_of(&state, 606).await;
        assert!(muted.groups.is_empty());
        assert_eq!(muted.speakers, strings(&["admin"]));
        assert!(!is_private(&state, 606).await);

        // It holds for people: the closed one takes only `*`
        let (_bob, bob) = register(&state, "bob").await;
        let ann_id = account(&state, "ann").await.id.0;
        let groups = gate_of(&state, 603).await.groups;
        assert!(!state.passes(sid_of(&state, bob.id), &groups));
        assert!(state.passes(sid_of(&state, ann_id), &groups));
        // ... and it is kept, so a start does not open it
        let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_gates \
                     WHERE conv = 'c:dc-603' AND may_join = 'admin'";
        assert_eq!(count(&state, q).await, 1);
        let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_gates WHERE conv = 'c:dc-605'";
        assert_eq!(count(&state, q).await, 0);
    }

    #[tokio::test]
    async fn a_list_past_sixteen_is_narrower_and_never_wider() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let ids: Vec<u64> = (21..41).collect();
        let rows = ids
            .iter()
            .map(|id| role(*id, &format!("group{id}"), 0))
            .collect();
        roles(&mut ann, run, rows).await;
        let mut wide = a_channel(601, "wide");
        wide.see = ImportGate::Roles(ids);
        assert!(channels(&mut ann, run, vec![wide]).await.is_empty());
        let groups = gate_of(&state, 601).await.groups;
        assert_eq!(groups.len(), crate::gates::MAX_GROUPS);
        assert!(groups.contains(&"group21".to_string()));
        assert!(!groups.contains(&"group40".to_string()));
    }

    #[tokio::test]
    async fn who_may_not_see_it_is_not_told() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let (mut bob, bob_info) = register(&state, "bob").await;
        settled(&mut bob).await;
        settled(&mut ann).await;
        let mut secret = a_channel(601, "secret");
        secret.see = ImportGate::Closed;
        let rows = vec![secret, a_channel(602, "open")];
        ann.send(&admin_op(AdminOp::ImportChannels { run, rows }, None))
            .await;
        let to_ann = heard(&mut ann).await;
        assert_eq!(told_of(&to_ann), ["secret", "open"]);
        let to_bob = heard(&mut bob).await;
        assert_eq!(told_of(&to_bob), ["open"]);
        assert_eq!(layouts_in(&to_bob), 1, "one a frame, not one a channel");
        let list = state.channel_list_for(sid_of(&state, bob_info.id)).await;
        assert!(list.iter().any(|c| c.name == "open"));
        assert!(!list.iter().any(|c| c.name == "secret"));
    }

    #[tokio::test]
    async fn general_text_imports_and_can_be_edited() {
        let (state, db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let rows = vec![a_channel(601, "general"), a_channel(602, "other")];
        assert!(channels(&mut ann, run, rows).await.is_empty());
        let (id, ..) = live(&state, 601).await.unwrap();
        let step = AdminOp::ChannelSave {
            id: Some(id),
            name: "general".into(),
            description: "edited".into(),
            text: true,
            auto_join: false,
            category: None,
            gate: None,
        };
        saved(&op(&mut ann, step, None).await);
        assert_eq!(live(&state, 601).await.unwrap().1.description, "edited");
        let after = super::super::layouts::restart(&db, Vec::new()).await;
        let (_, i, _, kept) = live(&after, 601).await.unwrap();
        assert!(kept);
        assert_eq!(
            (i.name.as_str(), i.description.as_str()),
            ("general", "edited")
        );
    }

    #[tokio::test]
    async fn a_second_general_is_refused() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let mut voice = a_channel(603, "General");
        voice.text = false;
        let rows = vec![
            a_channel(601, "general"),
            a_channel(602, "GENERAL"),
            voice,
            a_channel(604, "other"),
        ];
        let refused = channels(&mut ann, run, rows).await;
        assert_eq!(refused.len(), 2, "{refused:?}");
        assert_eq!(refused[0].0, 602);
        assert!(refused[0].1.contains("already exists"), "{refused:?}");
        assert_eq!(refused[1].0, 603);
        assert!(refused[1].1.contains("reserved"), "{refused:?}");
        assert!(live(&state, 602).await.is_none() && live(&state, 603).await.is_none());

        // In the app too, by making one or by renaming into it
        let r = op(&mut ann, save_op(None, "General", true, None), None).await;
        assert!(refusal_of(&r).contains("already exists"), "{r:?}");
        let (other, ..) = live(&state, 604).await.unwrap();
        let r = op(&mut ann, save_op(Some(other), "general", true, None), None).await;
        assert!(refusal_of(&r).contains("already exists"), "{r:?}");
        let r = op(&mut ann, save_op(None, "general", false, None), None).await;
        assert!(refusal_of(&r).contains("reserved"), "{r:?}");
        // Only the lobby's name is shared: any other stays one channel's, either way
        let mut room = a_channel(605, "Room");
        room.text = false;
        assert!(channels(&mut ann, run, vec![room]).await.is_empty());
        let r = op(&mut ann, save_op(None, "room", true, None), None).await;
        assert!(refusal_of(&r).contains("already exists"), "{r:?}");
        let refused = channels(&mut ann, run, vec![a_channel(606, "ROOM")]).await;
        assert!(refused[0].1.contains("already exists"), "{refused:?}");
    }

    /// `validate_entries` turns a voice `General` away before this is asked, so only here
    /// can it be seen that a voice channel gets no such pass.
    #[tokio::test]
    async fn only_a_text_channel_shares_the_lobbys_name() {
        use crate::layout::name_taken;
        let state = admin_state();
        let channels = state.channels.read().await;
        assert!(!name_taken(&channels, "general", true, None));
        assert!(name_taken(&channels, "general", false, None));
        // Nobody else's name is shared, and a channel does not clash with itself
        assert!(!name_taken(&channels, "lounge", true, None));
        assert!(!name_taken(&channels, "general", false, Some(0)));
    }

    #[tokio::test]
    async fn what_the_ledger_holds_is_left_alone() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let rows = vec![a_channel(601, "lounge"), a_channel(602, "other")];
        assert!(channels(&mut ann, run, rows.clone()).await.is_empty());
        let (id, ..) = live(&state, 601).await.unwrap();
        let budget = state.channel_budget.load(Ordering::Relaxed);
        group(&state, "crew", None, &[]).await;
        let gate = ChannelGate {
            groups: strings(&["crew"]),
            speakers: vec![],
        };
        let step = save_op(Some(id), "renamed by hand", true, Some(gate.clone()));
        saved(&op(&mut ann, step, None).await);
        let held = live(&state, 602).await.unwrap();
        settled(&mut ann).await;

        // A delta sends what Discord says, and that changes nothing here
        ann.send(&admin_op(AdminOp::ImportChannels { run, rows }, None))
            .await;
        let all = heard(&mut ann).await;
        assert!(told_of(&all).is_empty());
        assert_eq!(layouts_in(&all), 0, "nothing new, nobody told");
        let (same, i, g, _) = live(&state, 601).await.unwrap();
        assert_eq!(same, id);
        assert_eq!(i.name, "renamed by hand");
        assert_eq!(g, gate);
        assert_eq!(live(&state, 602).await.unwrap().0, held.0);
        assert_eq!(state.channel_budget.load(Ordering::Relaxed), budget);
        let items = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_items";
        assert_eq!(count(&state, items).await, 2);
    }

    /// Removed here, so nobody walks it and the delta goes on: no stop for every later run.
    #[tokio::test]
    async fn a_channel_deleted_by_hand_is_named_and_stays_gone() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let rows = vec![a_channel(601, "lounge"), a_channel(602, "other")];
        assert!(channels(&mut ann, run, rows.clone()).await.is_empty());
        let (id, ..) = live(&state, 601).await.unwrap();
        saved(&op(&mut ann, AdminOp::ChannelDelete { id }, None).await);
        let refused = channels(&mut ann, run, rows).await;
        assert_eq!(refused, [(601, "Removed here.".to_string())]);
        assert!(live(&state, 601).await.is_none(), "not made again");

        let r = op(
            &mut ann,
            messages_op(run, 601, None, 100, vec![a_row(100, 7, "hi")]),
            None,
        )
        .await;
        let AccountReply::Admin(AdminReply::ImportRefused { reason, channel }) = r else {
            panic!("{r:?}")
        };
        assert_eq!(channel, Some(601), "that channel, not the run: {reason}");
        assert_eq!(rows_here(&state).await, 0);
        // The run goes on
        let rows = vec![a_row(100, 7, "hi")];
        assert_eq!(acked(&mut ann, run, 602, None, 100, rows).await, (1, 0));
        end(&mut ann, run).await;
    }

    #[tokio::test]
    async fn a_list_past_one_frame_is_made_and_a_restart_loads_all() {
        let (state, db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let mut made = Vec::new();
        for first in (1000u64..).step_by(32).take(12) {
            let rows: Vec<ImportChannel> = (first..first + 32)
                .map(|id| {
                    let mut c = a_channel(id, &format!("channel {id}"));
                    c.description = "d".repeat(250);
                    c
                })
                .collect();
            assert!(channels(&mut ann, run, rows).await.is_empty());
            made.extend(first..first + 32);
        }
        // The control: it really would not fit one frame
        let one_frame = encode_server_msg(&ServerMessage::ChannelList {
            channels: state.channel_list().await,
        });
        assert!(one_frame.is_err() || one_frame.unwrap().len() > 60 * 1024);
        let n = made.len() as i64;
        let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_channels";
        assert_eq!(count(&state, q).await, n);
        let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_items WHERE kind = 2";
        assert_eq!(count(&state, q).await, n);

        let after = super::super::layouts::restart(&db, Vec::new()).await;
        for id in &made {
            assert!(live(&after, *id).await.is_some(), "{id} left out");
        }
    }

    #[tokio::test]
    async fn categories_past_the_cap_are_named_and_not_made() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, ann_info, secret) = admin_account(&state, "ann").await;
        let run = begin(&mut ann, &secret).await;
        let rows = (0..200u64)
            .map(|i| a_category(1000 + i, &format!("{i:0>64}")))
            .collect();
        assert!(categories(&mut ann, run, rows).await.is_empty());
        let again = vec![a_category(1200, "late"), a_category(1000, "again")];
        let refused = categories(&mut ann, run, again).await;
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!(refused[0].0, 1200);
        assert!(refused[0].1.contains("200"), "{refused:?}");
        let held = state.layout.read().await.categories.clone();
        assert_eq!(held.len(), 200);
        assert_eq!(held[0].name, format!("{:0>64}", 0), "made once, as it came");
        let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_items WHERE kind = 1";
        assert_eq!(count(&state, q).await, 200);
        let sid = sid_of(&state, ann_info.id);
        assert!(encode_server_msg(&crate::layout::for_session(&state, sid).await).is_ok());
    }

    #[tokio::test]
    async fn a_category_removed_by_hand_stays_removed() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let bad = vec![
            a_category(502, "a\u{200B}b"),
            a_category(503, "   "),
            a_category(504, &"x".repeat(65)),
            a_category(0, "no id"),
        ];
        let refused = categories(&mut ann, run, bad).await;
        let ids: Vec<u64> = refused.iter().map(|r| r.0).collect();
        assert_eq!(ids, [502, 503, 504, 0], "{refused:?}");
        assert!(state.layout.read().await.categories.is_empty());

        assert!(categories(&mut ann, run, vec![a_category(501, "Talk")])
            .await
            .is_empty());
        let id = state.layout.read().await.categories[0].id;
        let r = op(&mut ann, AdminOp::CategoryDelete { id }, None).await;
        saved(&r);
        assert!(categories(&mut ann, run, vec![a_category(501, "Talk")])
            .await
            .is_empty());
        assert!(state.layout.read().await.categories.is_empty());
        let mut c = a_channel(601, "lounge");
        c.category = Some(501);
        assert!(channels(&mut ann, run, vec![c]).await.is_empty());
        let place = state.layout.read().await.places["c:dc-601"];
        assert_eq!(place.category, None);
        // The next one made may get its id, and is nobody's import
        let r = op(
            &mut ann,
            AdminOp::CategorySave {
                id: None,
                name: "By hand".into(),
            },
            None,
        )
        .await;
        saved(&r);
        assert_eq!(state.layout.read().await.categories[0].id, id, "the same");
        let mut c = a_channel(602, "other");
        c.category = Some(501);
        assert!(channels(&mut ann, run, vec![c]).await.is_empty());
        let place = state.layout.read().await.places["c:dc-602"];
        assert_eq!(place.category, None);
    }

    #[tokio::test]
    async fn an_emote_is_in_the_ledger_once_and_a_delta_knows_it() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, run) = running(&state).await;
        let step = |run, dc_id, name: &str| AdminOp::ImportEmote {
            run,
            dc_id,
            name: name.into(),
        };
        let r = op(&mut ann, step(run, 701, "wave"), None).await;
        assert!(
            matches!(
                r,
                AccountReply::Admin(AdminReply::ImportAcked {
                    stored: 1,
                    skipped: 0
                })
            ),
            "{r:?}"
        );
        assert_eq!(cursors_after(&mut ann, 0).await.0, [(701, 1)]);
        for (id, name) in [
            (0, "wave"),
            (u64::MAX, "wave"),
            (702, "NOPE"),
            (702, "a"),
            (702, ""),
        ] {
            let r = op(&mut ann, step(run, id, name), None).await;
            assert!(frame_refusal(&r).contains("cannot be right"), "{r:?}");
        }
        assert_eq!(cursors_after(&mut ann, 0).await.0, [(701, 1)]);

        // Sent again by a later run: it stays the first run's, for that run's undo
        end(&mut ann, run).await;
        let run2 = begin(&mut ann, &secret).await;
        let r = op(&mut ann, step(run2, 701, "wave"), None).await;
        assert!(
            matches!(
                r,
                AccountReply::Admin(AdminReply::ImportAcked {
                    stored: 0,
                    skipped: 1
                })
            ),
            "{r:?}"
        );
        let q = format!(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_items \
                 WHERE kind = 3 AND dc_id = 701 AND local = 'wave' AND import_id = {run}"
        );
        assert_eq!(count(&state, &q).await, 1);
    }

    #[tokio::test]
    async fn cursors_say_how_far_and_what_was_never_walked() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, run) = running(&state).await;
        let rows = vec![
            a_channel(601, "one"),
            a_channel(602, "two"),
            a_channel(603, "three"),
        ];
        assert!(channels(&mut ann, run, rows).await.is_empty());
        let never = vec![(601, 0), (602, 0), (603, 0)];
        assert_eq!(cursors_after(&mut ann, 0).await, (never, false));

        let one = vec![a_row(50, 7, "x")];
        assert_eq!(acked(&mut ann, run, 601, None, 50, one).await, (1, 0));
        // Walked and empty is 1, so 0 can only mean it never was
        assert_eq!(acked(&mut ann, run, 602, None, 1, vec![]).await, (0, 0));
        let thread = vec![a_row(90, 7, "x")];
        assert_eq!(
            acked(&mut ann, run, 601, Some(70), 90, thread).await,
            (1, 0)
        );
        let want = vec![(70, 90), (601, 50), (602, 1), (603, 0)];
        assert_eq!(cursors_after(&mut ann, 0).await.0, want);
        assert_eq!(
            cursors_after(&mut ann, 601).await.0,
            [(602, 1), (603, 0)],
            "past that uid"
        );

        // Only up, whatever comes again; the most of the runs not undone
        acked(&mut ann, run, 601, None, 40, vec![]).await;
        assert_eq!(cursors_after(&mut ann, 600).await.0[0], (601, 50));
        end(&mut ann, run).await;
        let run2 = begin(&mut ann, &secret).await;
        acked(&mut ann, run2, 601, None, 60, vec![]).await;
        assert_eq!(cursors_after(&mut ann, 600).await.0[0], (601, 60));
        let undo = format!("UPDATE voipc_imports SET undone_at = 5 WHERE id = {run2}");
        sql(&state, &undo).await;
        assert_eq!(cursors_after(&mut ann, 600).await.0[0], (601, 50));
        sql(&state, "UPDATE voipc_imports SET undone_at = 5").await;
        assert_eq!(cursors_after(&mut ann, 0).await, (vec![], false));
    }

    #[tokio::test]
    async fn cursors_come_in_pages_that_fit_and_need_no_run() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, secret) = admin_account(&state, "ann").await;
        assert_eq!(cursors_after(&mut ann, 0).await, (vec![], false), "no run");
        let run = begin(&mut ann, &secret).await;
        let top = 1_454_987_148_113_234_751i64;
        let fill = format!(
            "INSERT INTO voipc_import_cursors (uid, import_id, high) \
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2001) \
                 SELECT {top} + i, {run}, {top} + i FROM n"
        );
        sql(&state, &fill).await;
        let (first, more) = cursors_after(&mut ann, 0).await;
        assert_eq!(first.len(), 2000);
        assert!(more);
        assert!(first.windows(2).all(|w| w[0].0 < w[1].0));
        let frame = ServerMessage::Account(AccountReply::Admin(AdminReply::ImportCursors {
            rows: first.clone(),
            more,
        }));
        assert!(encode_server_msg(&frame).is_ok());
        let last = first.last().unwrap().0;
        let (rest, more) = cursors_after(&mut ann, last).await;
        assert_eq!(rest.len(), 1);
        assert!(!more);
        assert_eq!(cursors_after(&mut ann, u64::MAX).await, (vec![], false));
    }

    #[tokio::test]
    async fn a_group_save_that_would_not_fit_is_refused() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, secret) = admin_account(&state, "ann").await;
        let store = relay_of(&state).store();
        let long = "d".repeat(255);
        let frame = |groups: Vec<GroupInfo>| {
            let reply = AccountReply::Admin(AdminReply::Groups { groups });
            encode_server_msg(&ServerMessage::Account(reply)).map_or(usize::MAX, |b| b.len())
        };
        // Up to just under what one frame of the list is allowed
        let mut n = 0;
        loop {
            let held = relay_of(&state).groups_in_order().await.unwrap();
            let held = held
                .into_iter()
                .map(|(r, _)| GroupInfo {
                    name: r.name,
                    description: r.description,
                    badge: r.badge.unwrap_or_default(),
                    scopes: r.scopes,
                    builtin: r.builtin,
                })
                .collect();
            if frame(held) > 60 * 1024 - 300 {
                break;
            }
            store
                .create_role_with_scopes(&format!("filler{n}"), &long, None, &[])
                .await
                .unwrap();
            n += 1;
        }
        let info = |name: &str, description: &str| GroupInfo {
            name: name.into(),
            description: description.into(),
            badge: String::new(),
            scopes: vec![],
            builtin: false,
        };
        let step = |create, group| AdminOp::GroupSave { create, group };
        let r = op(&mut ann, step(true, info("toolong", &long)), None).await;
        assert!(refusal_of(&r).contains("One group list"), "{r:?}");
        assert!(store.role_by_name("toolong").await.unwrap().is_none());
        // The control: one that fits passes, and the panel still gets its list
        let r = op(
            &mut ann,
            step(true, info("short", "s")),
            Some(code(&secret)),
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
            "{r:?}"
        );
        // An edit can pass it just the same, and one that fits does not
        let r = op(&mut ann, step(false, info("short", &long)), None).await;
        assert!(refusal_of(&r).contains("One group list"), "{r:?}");
        let r = op(&mut ann, step(false, info("short", "still short")), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
            "{r:?}"
        );
        let edited = store.role_by_name("short").await.unwrap().unwrap();
        assert_eq!(edited.description, "still short");
    }

    #[tokio::test]
    async fn too_many_rows_refuse_the_frame_whole() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
            .await
            .is_empty());
        let cats: Vec<ImportCategory> = (0..201).map(|i| a_category(1 + i, "c")).collect();
        let chans: Vec<ImportChannel> = (0..33)
            .map(|i| a_channel(1000 + i, &format!("c{i}")))
            .collect();
        let threads: Vec<ImportThread> = (0..201)
            .map(|i| ImportThread {
                id: 2000 + i,
                parent: 601,
                owner: None,
                name: "t".into(),
                replies: 0,
            })
            .collect();
        let msgs: Vec<ImportMessage> = (0..101).map(|i| a_row(3000 + i, 7, "m")).collect();
        for step in [
            AdminOp::ImportCategories { run, rows: cats },
            AdminOp::ImportChannels { run, rows: chans },
            AdminOp::ImportThreads { run, rows: threads },
            messages_op(run, 601, None, 3100, msgs),
        ] {
            let r = op(&mut ann, step, None).await;
            let why = frame_refusal(&r);
            assert!(
                why.contains("Too many") || why.contains("cannot be right"),
                "{why}"
            );
        }
        assert!(state.layout.read().await.categories.is_empty());
        assert!(live(&state, 1000).await.is_none());
        assert_eq!(rows_here(&state).await, 0);
    }

    // ── The archive: what a run files ──

    fn a_row(id: u64, author: u64, body: &str) -> ImportMessage {
        ImportMessage {
            id,
            author: Some(author),
            author_name: "dan".into(),
            body: body.into(),
            reply_to: None,
            pinned: false,
            reactions: vec![],
            attachments: vec![],
        }
    }

    fn messages_op(
        run: i64,
        channel: u64,
        thread: Option<u64>,
        high: u64,
        rows: Vec<ImportMessage>,
    ) -> AdminOp {
        AdminOp::ImportMessages {
            run,
            channel,
            thread,
            high,
            rows,
        }
    }

    async fn acked(
        c: &mut Client,
        run: i64,
        channel: u64,
        thread: Option<u64>,
        high: u64,
        rows: Vec<ImportMessage>,
    ) -> (u32, u32) {
        match op(c, messages_op(run, channel, thread, high, rows), None).await {
            AccountReply::Admin(AdminReply::ImportAcked { stored, skipped }) => (stored, skipped),
            other => panic!("{other:?}"),
        }
    }

    async fn threads(c: &mut Client, run: i64, rows: Vec<ImportThread>) -> (u32, u32) {
        match op(c, AdminOp::ImportThreads { run, rows }, None).await {
            AccountReply::Admin(AdminReply::ImportAcked { stored, skipped }) => (stored, skipped),
            other => panic!("{other:?}"),
        }
    }

    fn a_thread(id: u64, parent: u64, name: &str, replies: u32) -> ImportThread {
        ImportThread {
            id,
            parent,
            owner: None,
            name: name.into(),
            replies,
        }
    }

    async fn row_at(
        state: &ServerState,
        channel: i64,
        thread: i64,
        id: i64,
    ) -> Option<crate::accounts::archive::ArchivedRow> {
        crate::accounts::archive::archived_row(relay_of(state), channel, thread, id)
            .await
            .unwrap()
    }

    async fn rows_here(state: &ServerState) -> i64 {
        count(state, "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive").await
    }

    async fn wish(state: &ServerState, author: i64, low: i64, high: i64, erase: bool) {
        let q = format!(
            "INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at) \
                 VALUES ({author}, 0, {low}, {high}, {erase}, 1)"
        );
        sql(state, &q).await;
        crate::accounts::archive::load(relay_of(state))
            .await
            .unwrap();
    }

    /// A run with one open channel, 601, to file under.
    async fn filing(state: &Arc<ServerState>) -> (Client, Vec<u8>, i64) {
        let (mut ann, secret, run) = running(state).await;
        assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
            .await
            .is_empty());
        (ann, secret, run)
    }

    #[tokio::test]
    async fn messages_and_threads_need_the_acknowledgement() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let thread = a_thread(90, 601, "t", 1);
        let row = a_row(100, 7, "hi");

        for options in [
            ImportOptions {
                messages: false,
                ..all_on()
            },
            ImportOptions {
                acknowledged: false,
                ..all_on()
            },
        ] {
            // Begun again, which is what a client without the tick would do
            assert_eq!(begin_under(&mut ann, options).await, run);
            let r = op(
                &mut ann,
                messages_op(run, 601, None, 100, vec![row.clone()]),
                None,
            )
            .await;
            assert!(frame_refusal(&r).contains("did not say yes"), "{r:?}");
            let r = op(
                &mut ann,
                AdminOp::ImportThreads {
                    run,
                    rows: vec![thread.clone()],
                },
                None,
            )
            .await;
            assert!(frame_refusal(&r).contains("did not say yes"), "{r:?}");
            assert_eq!(rows_here(&state).await, 0);
        }
        // The control
        assert_eq!(begin_under(&mut ann, all_on()).await, run);
        assert_eq!(threads(&mut ann, run, vec![thread]).await, (1, 0));
        assert_eq!(
            acked(&mut ann, run, 601, None, 100, vec![row]).await,
            (1, 0)
        );
        assert_eq!(rows_here(&state).await, 2);
    }

    #[tokio::test]
    async fn a_bad_id_or_an_oversize_body_refuses_the_frame() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let past = i64::MAX as u64 + 1;
        let good = || a_row(100, 7, "hi");
        let cases = [
            messages_op(run, 0, None, 100, vec![good()]),
            messages_op(run, past, None, 100, vec![good()]),
            messages_op(run, 601, Some(0), 100, vec![good()]),
            messages_op(run, 601, Some(past), 100, vec![good()]),
            messages_op(run, 601, None, 0, vec![good()]),
            messages_op(run, 601, None, past, vec![good()]),
            messages_op(run, 601, None, 100, vec![a_row(0, 7, "hi")]),
            messages_op(run, 601, None, past, vec![a_row(past, 7, "hi")]),
            messages_op(run, 601, None, 100, vec![a_row(100, 0, "hi")]),
            messages_op(run, 601, None, 100, vec![a_row(100, past, "hi")]),
            messages_op(
                run,
                601,
                None,
                100,
                vec![ImportMessage {
                    reply_to: Some(past),
                    ..good()
                }],
            ),
            messages_op(
                run,
                601,
                None,
                100,
                vec![good(), a_row(101, 7, &"b".repeat(IMPORT_BODY_BYTES + 1))],
            ),
        ];
        for step in cases {
            let r = op(&mut ann, step.clone(), None).await;
            assert!(frame_refusal(&r).contains("cannot be right"), "{step:?}");
        }
        assert_eq!(rows_here(&state).await, 0, "whole, so none of it");
        assert_eq!(cursors_after(&mut ann, 0).await.0, [(601, 0)]);
        for bad in [
            a_thread(0, 601, "t", 0),
            a_thread(past, 601, "t", 0),
            a_thread(90, 0, "t", 0),
            a_thread(90, past, "t", 0),
        ] {
            let step = AdminOp::ImportThreads {
                run,
                rows: vec![bad],
            };
            let r = op(&mut ann, step, None).await;
            assert!(frame_refusal(&r).contains("cannot be right"), "{r:?}");
        }
        // The control: right at the limit it fits
        let rows = vec![a_row(100, 7, &"b".repeat(IMPORT_BODY_BYTES))];
        assert_eq!(acked(&mut ann, run, 601, None, 100, rows).await, (1, 0));
    }

    #[tokio::test]
    async fn cloud_off_refuses_a_frame() {
        let (state, _db, _) =
            relay_then(RegistrationMode::Open, |c, _| c.accounts.cloud = false).await;
        let (mut ann, _, secret) = admin_account(&state, "ann").await;
        let options = ImportOptions {
            messages: false,
            acknowledged: false,
            ..all_on()
        };
        let step = AdminOp::ImportBegin {
            guild_id: GUILD.into(),
            options,
            backup_taken: false,
        };
        let r = op(&mut ann, step, Some(code(&secret))).await;
        let AccountReply::Admin(AdminReply::ImportBackingUp { run }) = r else {
            panic!("{r:?}")
        };
        begun(&mut ann).await;
        assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
            .await
            .is_empty());
        let said = crate::accounts::archive::may_file(&state, relay_of(&state), 601)
            .await
            .unwrap();
        assert!(said.unwrap_err().contains("cloud"), "{said:?}");

        // The control: the same channel, and a server that keeps messages
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
            .await
            .is_empty());
        let said = crate::accounts::archive::may_file(&state, relay_of(&state), 601)
            .await
            .unwrap();
        assert_eq!(said, Ok(()));
    }

    #[tokio::test]
    async fn an_upsert_replaces_the_text_and_keeps_its_first_run() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, run) = filing(&state).await;
        let rows = vec![a_row(100, 7, "first words")];
        assert_eq!(acked(&mut ann, run, 601, None, 100, rows).await, (1, 0));
        end(&mut ann, run).await;
        let run2 = begin(&mut ann, &secret).await;
        assert_ne!(run, run2);
        let mut again = a_row(100, 8, "second words");
        again.author_name = "eve".into();
        again.reply_to = Some(50);
        again.pinned = true;
        again.reactions = vec![ImportReaction {
            emoji: "x".into(),
            count: 2,
        }];
        let newer = a_row(101, 7, "newer");
        let rows = vec![again, newer];
        assert_eq!(acked(&mut ann, run2, 601, None, 101, rows).await, (2, 0));
        let row = row_at(&state, 601, 0, 100).await.unwrap();
        assert_eq!(row.body, "second words");
        assert_eq!((row.author, row.name.as_str()), (Some(8), "eve"));
        assert_eq!((row.reply_to, row.pinned), (Some(50), true));
        assert!(row.reactions.is_some());
        assert_eq!(
            row.import_id, run,
            "undoing a delta leaves what it did not bring"
        );
        assert_eq!(row_at(&state, 601, 0, 101).await.unwrap().import_id, run2);
        // Each run's count, so a preview needs no scan
        let q = format!("SELECT CAST(archive_rows AS BIGINT) FROM voipc_imports WHERE id = {run}");
        assert_eq!(count(&state, &q).await, 1);
        let q = format!("SELECT CAST(archive_rows AS BIGINT) FROM voipc_imports WHERE id = {run2}");
        assert_eq!(count(&state, &q).await, 2);
    }

    /// The cut that matters: a cursor past what was stored loses it for good.
    #[tokio::test]
    async fn the_cursor_and_the_rows_land_together() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        // The transaction's last write fails
        sql(
            &state,
            "CREATE TRIGGER stop_it BEFORE UPDATE ON voipc_imports \
                 BEGIN SELECT RAISE(ABORT, 'stopped'); END",
        )
        .await;
        let step = messages_op(run, 601, None, 100, vec![a_row(100, 7, "hi")]);
        let r = op(&mut ann, step.clone(), None).await;
        assert!(frame_refusal(&r).contains("could not keep"), "{r:?}");
        assert_eq!(rows_here(&state).await, 0);
        assert_eq!(cursors_after(&mut ann, 0).await.0, [(601, 0)]);
        // The control: nothing else stopped it
        sql(&state, "DROP TRIGGER stop_it").await;
        let r = op(&mut ann, step, None).await;
        assert!(
            matches!(
                r,
                AccountReply::Admin(AdminReply::ImportAcked { stored: 1, .. })
            ),
            "{r:?}"
        );
        assert_eq!(rows_here(&state).await, 1);
        assert_eq!(cursors_after(&mut ann, 0).await.0, [(601, 100)]);
    }

    #[tokio::test]
    async fn a_row_stays_in_its_limits_whatever_the_importer_did() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let wide = "\u{1F389}";
        let mut row = a_row(100, 7, "line one\nline\ttwo\u{0}\u{1}\r");
        row.author_name = format!("a\u{200B}\u{202E}{}", "x".repeat(70));
        row.reply_to = Some(50);
        row.pinned = true;
        row.reactions = (0..25)
            .map(|count| ImportReaction {
                emoji: format!("\u{0}{}", wide.repeat(70)),
                count,
            })
            .collect();
        row.attachments = (0..25)
            .map(|id| ImportAttachment {
                id,
                name: format!("\u{0}{}", wide.repeat(200)),
                bytes: 5,
                mime: "m".repeat(100),
            })
            .collect();
        let plain = a_row(101, 7, "plain");
        let rows = vec![row, plain];
        assert_eq!(acked(&mut ann, run, 601, None, 101, rows).await, (2, 0));

        let row = row_at(&state, 601, 0, 100).await.unwrap();
        assert_eq!(row.body, "line one\nline\ttwo", "its lines, and no NUL");
        assert_eq!(row.name, format!("a{}", "x".repeat(63)));
        assert_eq!(
            (row.author, row.reply_to, row.pinned),
            (Some(7), Some(50), true)
        );
        let reactions: Vec<ArchiveReaction> =
            serde_json::from_str(row.reactions.as_deref().unwrap()).unwrap();
        assert_eq!(reactions.len(), 20);
        assert_eq!(reactions[0].emoji, wide.repeat(64));
        assert_eq!(reactions[19].count, 19);
        let files: Vec<ImportAttachment> =
            serde_json::from_str(row.attachments.as_deref().unwrap()).unwrap();
        assert_eq!(files.len(), 20);
        assert_eq!(files[3].name, wide.repeat(128));
        assert_eq!(files[3].mime, "m".repeat(64));
        // Most rows pay nothing for what they do not have
        let plain = row_at(&state, 601, 0, 101).await.unwrap();
        assert_eq!((plain.reactions, plain.attachments), (None, None));
        assert_eq!(plain.thread_name, None);
    }

    /// A gate opened between runs: what was private on Discord must not land where
    /// everyone can read it.
    #[tokio::test]
    async fn a_private_channel_takes_no_rows_without_a_gate() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let mut staff = a_channel(602, "staff");
        staff.see = ImportGate::Closed;
        assert!(channels(&mut ann, run, vec![staff.clone()])
            .await
            .is_empty());
        assert!(is_private(&state, 602).await);
        let rows = vec![a_row(100, 7, "behind its gate")];
        assert_eq!(acked(&mut ann, run, 602, None, 100, rows).await, (1, 0));

        let (id, ..) = live(&state, 602).await.unwrap();
        let open = ChannelGate::default();
        let step = AdminOp::GateSet {
            channel_id: id,
            gate: open,
        };
        let r = op(&mut ann, step, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );

        let rows = vec![a_row(101, 7, "now open to all")];
        let r = op(&mut ann, messages_op(run, 602, None, 101, rows), None).await;
        let AccountReply::Admin(AdminReply::ImportRefused { reason, channel }) = r else {
            panic!("{r:?}")
        };
        assert_eq!(channel, Some(602), "that channel, and the run goes on");
        assert!(reason.contains("private"), "{reason}");
        assert!(row_at(&state, 602, 0, 101).await.is_none());
        assert_eq!(rows_here(&state).await, 1);
        // A thread's name says as much, so not that either
        let rows = vec![a_thread(90, 602, "their plans", 1)];
        assert_eq!(threads(&mut ann, run, rows).await, (0, 1));
        assert!(row_at(&state, 602, 0, 90).await.is_none());

        // Sent again it is named, and left alone: an import never clears the mark
        let named = channels(&mut ann, run, vec![staff]).await;
        assert_eq!(named.len(), 1, "{named:?}");
        assert!(is_private(&state, 602).await);
        // The control: one that never was private takes rows with no gate at all
        assert!(!is_private(&state, 601).await);
        let rows = vec![a_row(102, 7, "open")];
        assert_eq!(acked(&mut ann, run, 601, None, 102, rows).await, (1, 0));
        // A gate back on, and it takes them again
        let step = AdminOp::GateSet {
            channel_id: id,
            gate: ChannelGate {
                groups: strings(&["admin"]),
                speakers: vec![],
            },
        };
        op(&mut ann, step, None).await;
        let rows = vec![a_row(103, 7, "behind a gate again")];
        assert_eq!(acked(&mut ann, run, 602, None, 103, rows).await, (1, 0));
    }

    #[tokio::test]
    async fn a_deleted_newest_row_does_not_come_back() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, run) = filing(&state).await;
        let rows = vec![a_row(100, 7, "older"), a_row(101, 7, "newest")];
        assert_eq!(acked(&mut ann, run, 601, None, 101, rows).await, (2, 0));
        sql(&state, "DELETE FROM voipc_archive WHERE dc_id = 101").await;
        wish(&state, 7, 101, 101, true).await;

        let sent = || vec![a_row(100, 7, "older again"), a_row(101, 7, "newest again")];
        assert_eq!(acked(&mut ann, run, 601, None, 101, sent()).await, (1, 1));
        assert!(row_at(&state, 601, 0, 101).await.is_none());
        // The control: its neighbour by the same author took the frame
        let older = row_at(&state, 601, 0, 100).await.unwrap();
        assert_eq!(older.body, "older again");

        // The same through an undo and a run from the start, cursors gone with it
        sql(
            &state,
            "UPDATE voipc_imports SET undone_at = 5, archive_done_at = 5",
        )
        .await;
        sql(&state, "DELETE FROM voipc_import_items").await;
        let run2 = begin(&mut ann, &secret).await;
        assert_ne!(run, run2);
        assert_eq!(acked(&mut ann, run2, 601, None, 101, sent()).await, (1, 1));
        assert!(row_at(&state, 601, 0, 101).await.is_none());
    }

    /// A hide has no column and no update, so nothing filed can undo it: the row is there,
    /// and reading leaves it out.
    #[tokio::test]
    async fn a_hide_does_not_stop_a_row_arriving() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        wish(&state, 7, 0, i64::MAX, false).await;
        let rows = vec![a_row(100, 7, "hidden, not gone")];
        assert_eq!(acked(&mut ann, run, 601, None, 100, rows).await, (1, 0));
        assert!(row_at(&state, 601, 0, 100).await.is_some());
        use crate::accounts::archive::{verdict, Verdict};
        let wishes = relay_of(&state).wishes();
        assert_eq!(verdict(&wishes, Some(7), 601, 100), Verdict::Hidden);
        assert_eq!(verdict(&wishes, Some(8), 601, 100), Verdict::Shown);
    }

    /// Someone who asked to be out, and someone merely held while they link an old account
    /// or because a ban was lifted: only the first loses their posts.
    #[tokio::test]
    async fn leaving_out_stops_their_rows_and_holding_does_not() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        sql(
            &state,
            "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) VALUES \
                 (3001, FALSE, TRUE, 1), (3002, FALSE, FALSE, 1)",
        )
        .await;
        crate::accounts::archive::load(relay_of(&state))
            .await
            .unwrap();
        let rows = vec![
            a_row(100, 3001, "asked to be out"),
            a_row(101, 3002, "held"),
            a_row(102, 3003, "nobody said anything"),
        ];
        assert_eq!(acked(&mut ann, run, 601, None, 102, rows).await, (2, 1));
        assert!(row_at(&state, 601, 0, 100).await.is_none());
        assert!(row_at(&state, 601, 0, 101).await.is_some());
        assert!(row_at(&state, 601, 0, 102).await.is_some());
    }

    /// At a boot too: what stops a row is read from the database, not kept from before.
    #[tokio::test]
    async fn what_was_wished_holds_after_a_start() {
        let (state, db, _) = relay(RegistrationMode::Open).await;
        sql(
            &state,
            "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) VALUES (3001, TRUE, TRUE, 1)",
        )
        .await;
        let q = "INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at) \
                     VALUES (7, 601, 100, 100, FALSE, 1)";
        sql(&state, q).await;
        let after = super::super::layouts::restart(&db, Vec::new()).await;
        use crate::accounts::archive::{verdict, Verdict};
        let wishes = after.accounts.as_ref().unwrap().wishes();
        assert_eq!(verdict(&wishes, Some(3001), 1, 1), Verdict::Erased);
        assert_eq!(verdict(&wishes, Some(7), 601, 100), Verdict::Hidden);
        assert_eq!(verdict(&wishes, Some(7), 601, 101), Verdict::Shown);
    }

    #[tokio::test]
    async fn deleting_an_account_stops_its_rows_at_once() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let rows = vec![a_row(100, 1001, "before"), a_row(101, 1002, "another")];
        assert_eq!(acked(&mut ann, run, 601, None, 101, rows).await, (2, 0));
        let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        prove_with_discord(&state, &mut c).await;
        delete_own(&mut c, None).await;
        // Nothing restarted, and nobody asked for the wishes again
        let rows = vec![a_row(110, 1001, "after"), a_row(111, 1002, "another")];
        assert_eq!(acked(&mut ann, run, 601, None, 111, rows).await, (1, 1));
        assert!(row_at(&state, 601, 0, 110).await.is_none());
        assert!(row_at(&state, 601, 0, 111).await.is_some());
    }

    #[tokio::test]
    async fn a_thread_from_a_message_annotates_that_row_whichever_comes_first() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        // The message first
        let rows = vec![a_row(100, 7, "starts it")];
        assert_eq!(acked(&mut ann, run, 601, None, 100, rows).await, (1, 0));
        let rows = vec![a_thread(100, 601, "Talk", 4)];
        assert_eq!(threads(&mut ann, run, rows).await, (1, 0));
        // The thread first
        let rows = vec![a_thread(200, 601, "Later", 2)];
        assert_eq!(threads(&mut ann, run, rows).await, (1, 0));
        let rows = vec![a_row(200, 8, "starts another")];
        assert_eq!(acked(&mut ann, run, 601, None, 200, rows).await, (1, 0));

        for (id, author, body, name, replies) in [
            (100, 7, "starts it", "Talk", 4),
            (200, 8, "starts another", "Later", 2),
        ] {
            let row = row_at(&state, 601, 0, id).await.unwrap();
            assert_eq!(row.author, Some(author));
            assert_eq!(row.body, body);
            assert_eq!(row.thread_name.as_deref(), Some(name));
            assert_eq!(row.replies, replies);
        }
        assert_eq!(rows_here(&state).await, 2, "one row each, not two");
    }

    /// Only `archive_threads` writes a thread's name and count: a message sent again does
    /// not wipe them, and a delta's new count leaves the text.
    #[tokio::test]
    async fn a_message_upsert_keeps_the_threads_name_and_count() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = vec![a_thread(100, 601, "Talk", 4)];
        threads(&mut ann, run, rows).await;
        let rows = vec![a_row(100, 7, "first")];
        acked(&mut ann, run, 601, None, 100, rows).await;
        let rows = vec![a_row(100, 7, "second")];
        acked(&mut ann, run, 601, None, 100, rows).await;
        let row = row_at(&state, 601, 0, 100).await.unwrap();
        assert_eq!(row.body, "second");
        assert_eq!((row.thread_name.as_deref(), row.replies), (Some("Talk"), 4));

        let rows = vec![a_thread(100, 601, "Talk more", 9)];
        threads(&mut ann, run, rows).await;
        let row = row_at(&state, 601, 0, 100).await.unwrap();
        assert_eq!(row.body, "second");
        assert_eq!(row.author, Some(7));
        assert_eq!(
            (row.thread_name.as_deref(), row.replies),
            (Some("Talk more"), 9)
        );
    }

    #[tokio::test]
    async fn a_thread_with_no_such_message_gets_a_root() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let name = format!("a\u{200B}{}", "\u{1F389}".repeat(150));
        let rows = vec![a_thread(300, 601, &name, 7)];
        assert_eq!(threads(&mut ann, run, rows).await, (1, 0));
        let row = row_at(&state, 601, 0, 300).await.unwrap();
        assert_eq!(row.author, None);
        assert_eq!((row.name.as_str(), row.body.as_str()), ("", ""));
        let want = format!("a{}", "\u{1F389}".repeat(99));
        assert_eq!(row.thread_name.as_deref(), Some(want.as_str()));
        assert_eq!((row.replies, row.import_id), (7, run));
    }

    /// A forum post's first message has the thread's id (topics/threads).
    #[tokio::test]
    async fn a_first_message_with_the_threads_id_is_the_root_and_not_filed_twice() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = vec![a_thread(400, 601, "A post", 1)];
        assert_eq!(threads(&mut ann, run, rows).await, (1, 0));
        let rows = vec![a_row(400, 7, "the post"), a_row(401, 8, "a reply")];
        assert_eq!(
            acked(&mut ann, run, 601, Some(400), 401, rows).await,
            (2, 0)
        );
        let root = row_at(&state, 601, 0, 400).await.unwrap();
        assert_eq!(root.body, "the post");
        assert_eq!(root.thread_name.as_deref(), Some("A post"));
        assert!(row_at(&state, 601, 400, 400).await.is_none(), "not twice");
        assert_eq!(row_at(&state, 601, 400, 401).await.unwrap().body, "a reply");
        // The thread's own cursor, not its channel's
        assert_eq!(cursors_after(&mut ann, 0).await.0, [(400, 401), (601, 0)]);
    }

    /// Threads of many channels share a frame: one that may not file loses only its own.
    #[tokio::test]
    async fn threads_of_a_channel_that_may_not_take_them_are_skipped() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        wish(&state, 0, 95, 95, true).await;
        let rows = vec![
            a_thread(90, 601, "fine", 1),
            a_thread(91, 999, "no such channel", 1),
            a_thread(92, 999, "nor this", 1),
            a_thread(95, 601, "someone had this removed", 1),
        ];
        assert_eq!(threads(&mut ann, run, rows).await, (1, 3));
        assert!(row_at(&state, 601, 0, 90).await.is_some());
        let wished = row_at(&state, 601, 0, 95).await.unwrap();
        assert_eq!(wished.thread_name.as_deref(), Some("Thread"));
        assert_eq!(rows_here(&state).await, 2, "only those two");
    }

    // ── Reading what came from Discord ──

    const JOIN: &str = "Join the channel first.";

    fn archive_answer(m: &ServerMessage) -> bool {
        match m {
            ServerMessage::Account(
                AccountReply::ArchivePage { .. }
                | AccountReply::ArchiveHits { .. }
                | AccountReply::ArchiveMineDone { .. }
                | AccountReply::ArchiveChannels { .. },
            ) => true,
            ServerMessage::Account(AccountReply::Error { request, .. }) => {
                request.starts_with("Archive")
            }
            _ => false,
        }
    }

    async fn asks(c: &mut Client, req: AccountRequest) -> AccountReply {
        c.send(&ClientMessage::Account(req)).await;
        let ServerMessage::Account(r) = c.expect("the archive's answer", archive_answer).await
        else {
            unreachable!()
        };
        r
    }

    fn fetch_of(channel_id: ChannelId, before: &str) -> AccountRequest {
        AccountRequest::ArchiveFetch {
            channel_id,
            thread: String::new(),
            before: before.into(),
            pinned: false,
        }
    }

    async fn page(
        c: &mut Client,
        channel_id: ChannelId,
        before: &str,
    ) -> (Vec<ArchiveRow>, String) {
        match asks(c, fetch_of(channel_id, before)).await {
            AccountReply::ArchivePage { rows, next, .. } => (rows, next),
            other => panic!("{other:?}"),
        }
    }

    /// What this connection can read of a channel's flow, newest first.
    async fn reads(c: &mut Client, channel_id: ChannelId) -> Vec<String> {
        let rows = page(c, channel_id, "").await.0;
        rows.into_iter().map(|r| r.body).collect()
    }

    async fn enter(c: &mut Client, channel_id: ChannelId) {
        c.send(&ClientMessage::JoinChannel {
            channel_id,
            password: None,
        })
        .await;
        let joined = text_joined(channel_id);
        c.expect("in the channel", |m| {
            joined(m)
                || matches!(m, ServerMessage::UserList { channel_id: c, .. } if *c == channel_id)
        })
        .await;
    }

    /// Someone with this Discord linked, standing in a channel.
    async fn standing(
        state: &Arc<ServerState>,
        name: &str,
        dc_id: u64,
        channel_id: ChannelId,
    ) -> Client {
        let (mut c, info) = register(state, name).await;
        link_directly(state, AccountId(info.id), &dc_id.to_string()).await;
        enter(&mut c, channel_id).await;
        c
    }

    async fn lounge(state: &ServerState) -> ChannelId {
        live(state, 601).await.unwrap().0
    }

    async fn tidied(state: &ServerState) -> u64 {
        crate::accounts::archive::tidy(state, relay_of(state))
            .await
            .unwrap()
    }

    /// `n` rows straight into the table, as a real import would have left them.
    async fn seed(state: &ServerState, channel: i64, thread: i64, from: i64, n: i64, by: i64) {
        let q = format!(
            "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i + 1 < {n})
                 INSERT INTO voipc_archive (channel, thread, dc_id, author_dc_id, author_name, body, import_id)
                 SELECT {channel}, {thread}, {from} + i, {by}, 'dan', 'row ' || i, 1 FROM s"
        );
        sql(state, &q).await;
    }

    fn kicked(relay: &crate::accounts::Relay) -> bool {
        let woke = relay.archive_kick.notified();
        futures_now(woke)
    }

    /// Whether a future is ready at once.
    fn futures_now<F: std::future::Future>(f: F) -> bool {
        let mut f = std::pin::pin!(f);
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        f.as_mut().poll(&mut cx).is_ready()
    }

    #[tokio::test]
    async fn a_member_standing_in_the_channel_reads_its_archive() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        const SNOWFLAKE: u64 = 1_454_987_148_113_234_751;
        let row = ImportMessage {
            reply_to: Some(SNOWFLAKE - 1),
            pinned: true,
            reactions: vec![ImportReaction {
                emoji: ":wave:".into(),
                count: 3,
            }],
            attachments: vec![ImportAttachment {
                id: 9,
                name: "secret-plans.pdf".into(),
                bytes: 1,
                mime: "application/pdf".into(),
            }],
            ..a_row(SNOWFLAKE, 7, "hello **there**")
        };
        acked(&mut ann, run, 601, None, SNOWFLAKE, vec![row]).await;
        let id = lounge(&state).await;

        let (mut bea, _) = register(&state, "bea").await;
        let r = asks(&mut bea, fetch_of(id, "")).await;
        assert_eq!(refusal_of(&r), JOIN, "not standing in it reads nothing");
        enter(&mut bea, id).await;
        let (rows, next) = page(&mut bea, id, "").await;
        assert_eq!(next, "", "nothing older");
        assert_eq!(
            rows,
            [ArchiveRow {
                id: SNOWFLAKE.to_string(),
                author: "dan".into(),
                author_id: String::new(),
                at_ms: discord::snowflake_ms(SNOWFLAKE as i64) as u64,
                body: "hello **there**".into(),
                thread: String::new(),
                reply_to: (SNOWFLAKE - 1).to_string(),
                reactions: vec![ArchiveReaction {
                    emoji: ":wave:".into(),
                    count: 3
                }],
                pinned: true,
                thread_name: String::new(),
                replies: 0,
                mine: false,
                hidden: false,
            }]
        );
        // A Discord id is for `*`, and only `*`
        enter(&mut ann, id).await;
        let (rows, _) = page(&mut ann, id, "").await;
        assert_eq!(rows[0].author_id, "7");
        // A page from below it is empty, and a bad id is no page
        assert!(page(&mut bea, id, &SNOWFLAKE.to_string())
            .await
            .0
            .is_empty());
        let r = asks(&mut bea, fetch_of(id, "not a number")).await;
        assert!(refusal_of(&r).contains("Discord id"));
    }

    #[tokio::test]
    async fn an_unknown_channel_and_a_gated_one_answer_alike() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let staff = ImportChannel {
            see: ImportGate::Closed,
            ..a_channel(602, "staff")
        };
        assert!(channels(&mut ann, run, vec![staff]).await.is_empty());
        acked(&mut ann, run, 602, None, 100, vec![a_row(100, 7, "ours")]).await;
        let gated = live(&state, 602).await.unwrap().0;
        let (mut bea, _) = register(&state, "bea").await;
        let a = refusal_of(&asks(&mut bea, fetch_of(gated, "")).await);
        let b = refusal_of(&asks(&mut bea, fetch_of(9_999, "")).await);
        assert_eq!(a, JOIN);
        assert_eq!(a, b);
        // The control: `*` stands in it and reads
        enter(&mut ann, gated).await;
        assert_eq!(reads(&mut ann, gated).await, ["ours"]);
    }

    #[tokio::test]
    async fn a_guest_gets_nothing() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hi")]).await;
        let id = lounge(&state).await;
        let mut gus = connect(&state, "gus#0001", LO).await;
        enter(&mut gus, id).await;
        gus.send(&ClientMessage::Account(fetch_of(id, ""))).await;
        let got = gus.expect("the refusal", |m| reply(m).is_some()).await;
        let ServerMessage::Account(r) = got else {
            unreachable!()
        };
        assert!(refusal_of(&r).contains("Sign in"), "{r:?}");
    }

    #[tokio::test]
    async fn an_anonymous_channel_serves_no_archive() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hi")]).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 8, id).await;
        assert_eq!(reads(&mut bea, id).await, ["hi"]);
        state
            .channels
            .write()
            .await
            .get_mut(&id)
            .unwrap()
            .info
            .anonymous = true;
        assert_eq!(refusal_of(&asks(&mut bea, fetch_of(id, "")).await), JOIN);
    }

    /// Reading must not hang on `voipc_members`: that list is opt-in and stops at `kept_seats`.
    #[tokio::test]
    async fn a_member_past_the_seats_reads_too() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hi")]).await;
        let id = lounge(&state).await;
        let q = "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i + 1 < 5000)
                 INSERT INTO acct_users (id, username, display_name, status, created_at)
                 SELECT randomblob(16), 'x' || i, 'x', 'active', 1 FROM s";
        sql(&state, q).await;
        sql(
            &state,
            "INSERT INTO voipc_members (conv, account, joined_at)
                 SELECT 'c:dc-601', id, 0 FROM acct_users WHERE display_name = 'x'",
        )
        .await;
        let mut bea = standing(&state, "bea", 8, id).await;
        // The control: the list is full, and she is not on it
        bea.send(&ClientMessage::Account(AccountRequest::LogJoin {
            conv: "c:dc-601".into(),
        }))
        .await;
        let said = bea.expect("the refusal", |m| reply(m).is_some()).await;
        assert!(
            matches!(said, ServerMessage::Account(AccountReply::Error { .. })),
            "{said:?}"
        );
        assert_eq!(reads(&mut bea, id).await, ["hi"]);
    }

    #[tokio::test]
    async fn losing_the_gate_ends_reading_at_once() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hi")]).await;
        group(&state, "crew", None, &[]).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 8, id).await;
        assert_eq!(reads(&mut bea, id).await, ["hi"]);
        let gate = ChannelGate {
            groups: strings(&["crew"]),
            speakers: vec![],
        };
        let r = op(
            &mut ann,
            AdminOp::GateSet {
                channel_id: id,
                gate,
            },
            None,
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );
        assert_eq!(refusal_of(&asks(&mut bea, fetch_of(id, "")).await), JOIN);
    }

    /// A stale `members` entry is not what decides: the gate is asked as well.
    #[tokio::test]
    async fn a_gate_is_checked_even_when_present() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hi")]).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 8, id).await;
        state
            .channels
            .write()
            .await
            .get_mut(&id)
            .unwrap()
            .gate
            .groups = strings(&["crew"]);
        assert_eq!(refusal_of(&asks(&mut bea, fetch_of(id, "")).await), JOIN);
    }

    #[tokio::test]
    async fn reading_works_in_a_channel_hiding_its_members_and_with_cloud_off() {
        let (state, _db, _) =
            relay_then(RegistrationMode::Open, |c, _| c.accounts.cloud = false).await;
        let (mut ann, _, secret) = admin_account(&state, "ann").await;
        let step = AdminOp::ImportBegin {
            guild_id: GUILD.into(),
            options: ImportOptions {
                messages: false,
                acknowledged: false,
                ..all_on()
            },
            backup_taken: false,
        };
        let r = op(&mut ann, step, Some(code(&secret))).await;
        let AccountReply::Admin(AdminReply::ImportBackingUp { run }) = r else {
            panic!("{r:?}")
        };
        begun(&mut ann).await;
        assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
            .await
            .is_empty());
        // Rows already there keep being served
        seed(&state, 601, 0, 100, 1, 7).await;
        let id = lounge(&state).await;
        state
            .channels
            .write()
            .await
            .get_mut(&id)
            .unwrap()
            .info
            .hide_members = true;
        let mut bea = standing(&state, "bea", 8, id).await;
        assert_eq!(reads(&mut bea, id).await, ["row 0"]);
    }

    #[tokio::test]
    async fn a_channel_with_no_dc_key_answers_empty_without_a_read() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, _) = filing(&state).await;
        let id = lounge(&state).await;
        let (mut bea, _) = register(&state, "bea").await;
        let plain = create(&mut bea, "plain", true).await;
        enter(&mut ann, plain).await;
        enter(&mut ann, id).await;
        sql(&state, "DROP TABLE voipc_archive").await;
        let (rows, next) = page(&mut ann, plain, "").await;
        assert!(rows.is_empty() && next.is_empty());
        // The control: the channel that has one does read, and the answer says so
        let r = asks(&mut ann, fetch_of(id, "")).await;
        assert!(refusal_of(&r).contains("could not be read"), "{r:?}");
    }

    /// Every reply fits the frame it travels in, or it would not be sent at all, and
    /// nothing goes missing between them. The control: those rows in one reply do not fit.
    #[tokio::test]
    async fn pages_fit_a_frame_and_lose_nothing() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, _) = filing(&state).await;
        let wide = "\u{FC}".repeat(64);
        let reactions: Vec<ImportReaction> = (0..20)
            .map(|i| ImportReaction {
                emoji: format!("{i:02}{}", "\u{1F389}".repeat(62)),
                count: u32::MAX,
            })
            .collect();
        let reactions = serde_json::to_string(&reactions).unwrap();
        let q = format!(
            "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i + 1 < 100)
                 INSERT INTO voipc_archive (channel, thread, dc_id, author_dc_id, author_name, body, reply_to, reactions, thread_name, replies, pinned, import_id)
                 SELECT 601, 0, 1000 + i, 7, '{wide}', replace(hex(zeroblob(8192)), '00', '\u{FC}'), 5, '{reactions}', '{wide}{wide}', 2147483647, TRUE, 1 FROM s"
        );
        sql(&state, &q).await;
        let id = lounge(&state).await;
        enter(&mut ann, id).await;

        let (mut seen, mut before, mut pages) = (Vec::new(), String::new(), Vec::new());
        loop {
            // A release build asks faster than the relay's limit on one connection
            tokio::time::sleep(Duration::from_millis(25)).await;
            let reply = asks(&mut ann, fetch_of(id, &before)).await;
            let frame = ServerMessage::Account(reply.clone());
            voipc_protocol::codec::encode_server_msg(&frame).expect("fits");
            let AccountReply::ArchivePage { rows, next, .. } = reply else {
                panic!("{reply:?}")
            };
            assert!(!rows.is_empty());
            seen.extend(rows.iter().map(|r| r.id.parse::<i64>().unwrap()));
            pages.push(rows);
            if next.is_empty() {
                break;
            }
            before = next;
        }
        let want: Vec<i64> = (1000..1100).rev().collect();
        assert_eq!(seen, want, "all of them, once, newest first");
        assert!(pages.len() >= 25, "worst rows: {} pages", pages.len());

        let all: Vec<ArchiveRow> = pages.into_iter().flatten().collect();
        let frame = ServerMessage::Account(AccountReply::ArchivePage {
            channel_id: id,
            thread: String::new(),
            before: String::new(),
            pinned: false,
            rows: all,
            next: String::new(),
        });
        assert!(
            voipc_protocol::codec::encode_server_msg(&frame).is_err(),
            "the rows are big enough for this to test something"
        );
    }

    #[tokio::test]
    async fn a_page_of_erased_rows_still_moves_on() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (_ann, _, _) = filing(&state).await;
        seed(&state, 601, 0, 100, 5, 8).await;
        seed(&state, 601, 0, 1000, 250, 7).await;
        wish(&state, 7, 0, i64::MAX, true).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 9, id).await;
        let (rows, next) = page(&mut bea, id, "").await;
        assert!(rows.is_empty());
        assert_ne!(next, "", "a page of nothing still goes on");
        let (rows, next) = page(&mut bea, id, &next).await;
        assert_eq!(rows.len(), 5, "and gets to what is left");
        assert_eq!(next, "");
    }

    #[tokio::test]
    async fn pins_cross_threads_and_a_thread_reads_by_its_id() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        threads(&mut ann, run, vec![a_thread(100, 601, "Talk", 2)]).await;
        let flow = vec![ImportMessage {
            pinned: true,
            ..a_row(100, 7, "starts it")
        }];
        acked(&mut ann, run, 601, None, 100, flow).await;
        let replies = vec![
            a_row(101, 8, "plain reply"),
            ImportMessage {
                pinned: true,
                ..a_row(102, 8, "pinned reply")
            },
        ];
        acked(&mut ann, run, 601, Some(100), 102, replies).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 9, id).await;

        let (rows, _) = page(&mut bea, id, "").await;
        assert_eq!(rows.len(), 1, "a thread's rows are not in the flow");
        assert_eq!(rows[0].thread_name, "Talk");
        assert_eq!((rows[0].replies, rows[0].thread.as_str()), (2, ""));

        let of = |thread: &str, pinned: bool| AccountRequest::ArchiveFetch {
            channel_id: id,
            thread: thread.into(),
            before: String::new(),
            pinned,
        };
        let AccountReply::ArchivePage { rows, .. } = asks(&mut bea, of("100", false)).await else {
            panic!()
        };
        let got: Vec<_> = rows
            .iter()
            .map(|r| (r.body.as_str(), r.thread.as_str()))
            .collect();
        assert_eq!(got, [("pinned reply", "100"), ("plain reply", "100")]);
        let AccountReply::ArchivePage { rows, .. } = asks(&mut bea, of("", true)).await else {
            panic!()
        };
        let got: Vec<_> = rows.iter().map(|r| r.body.as_str()).collect();
        assert_eq!(got, ["pinned reply", "starts it"]);
    }

    // ── Searching it ──

    async fn searched(
        c: &mut Client,
        channel_id: ChannelId,
        query: &str,
        from: &str,
    ) -> (Vec<ArchiveRow>, String, u32) {
        let req = AccountRequest::ArchiveSearch {
            channel_id,
            query: query.into(),
            from: from.into(),
        };
        match asks(c, req).await {
            AccountReply::ArchiveHits {
                rows,
                next,
                scanned,
                query: said,
                ..
            } => {
                assert_eq!(said, query);
                (rows, next, scanned)
            }
            other => panic!("{other:?}"),
        }
    }

    /// All of it, a stretch at a time, as the pane goes on while `next` is set.
    async fn found(c: &mut Client, channel_id: ChannelId, query: &str) -> Vec<String> {
        let (mut all, mut from) = (Vec::new(), String::new());
        loop {
            let (rows, next, _) = searched(c, channel_id, query, &from).await;
            all.extend(rows.into_iter().map(|r| r.body));
            if next.is_empty() {
                return all;
            }
            from = next;
        }
    }

    fn text_rows(rows: &[(u64, u64, &str)]) -> Vec<ImportMessage> {
        rows.iter()
            .map(|(id, by, body)| a_row(*id, *by, body))
            .collect()
    }

    #[tokio::test]
    async fn search_ignores_case_and_accents_and_wants_every_word() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = text_rows(&[
            (100, 7, "Le CAF\u{C9} est ouvert"),
            (101, 7, "the cafe is shut"),
            (102, 7, "ouvert sans cafe\u{301}"),
            (103, 7, "nothing here"),
        ]);
        acked(&mut ann, run, 601, None, 103, rows).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 9, id).await;
        assert_eq!(found(&mut bea, id, "caf\u{E9}").await.len(), 3);
        assert_eq!(found(&mut bea, id, "CAFE").await.len(), 3);
        assert_eq!(
            found(&mut bea, id, "OUVERT  cafe").await,
            ["ouvert sans cafe\u{301}", "Le CAF\u{C9} est ouvert"],
            "every word, in any order, newest first"
        );
        assert!(found(&mut bea, id, "cafe absent").await.is_empty());
    }

    /// A `LIKE` would take both of these as wildcards.
    #[tokio::test]
    async fn percent_and_underscore_are_plain_characters() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = text_rows(&[
            (100, 7, "at 100% here"),
            (101, 7, "at 100 now"),
            (102, 7, "a_b"),
            (103, 7, "axb"),
        ]);
        acked(&mut ann, run, 601, None, 103, rows).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 9, id).await;
        assert_eq!(found(&mut bea, id, "100%").await, ["at 100% here"]);
        assert_eq!(found(&mut bea, id, "a_b").await, ["a_b"]);
    }

    #[tokio::test]
    async fn search_finds_the_author_and_the_thread_name() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        threads(&mut ann, run, vec![a_thread(100, 601, "Holiday plans", 1)]).await;
        let rows = vec![
            ImportMessage {
                author_name: "Zo\u{EB}".into(),
                ..a_row(101, 7, "unrelated words")
            },
            a_row(102, 8, "neither"),
        ];
        acked(&mut ann, run, 601, None, 102, rows).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 9, id).await;
        assert_eq!(found(&mut bea, id, "zoe").await, ["unrelated words"]);
        let (rows, ..) = searched(&mut bea, id, "holiday", "").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].thread_name, "Holiday plans");
    }

    /// The flow, then the threads newest first, against what a walk of everything finds.
    #[tokio::test]
    async fn search_walks_the_flow_then_the_threads_and_misses_nothing() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (_ann, _, _) = filing(&state).await;
        // Across more than a chunk, in a flow and in three threads, with each hit known
        let (mut want_flow, mut want_threads) = (Vec::new(), Vec::new());
        let mut values = Vec::new();
        for id in 1000..4500i64 {
            let hit = id % 37 == 0;
            if hit {
                want_flow.push(id);
            }
            values.push(format!(
                "(601, 0, {id}, 7, 'dan', '{}', 1)",
                if hit { "needle" } else { "hay" }
            ));
        }
        for thread in [50i64, 60, 70] {
            for id in 5000..5100i64 {
                let id = id + thread * 1000;
                let hit = id % 11 == 0;
                if hit {
                    want_threads.push((thread, id));
                }
                values.push(format!(
                    "(601, {thread}, {id}, 7, 'dan', '{}', 1)",
                    if hit { "needle" } else { "hay" }
                ));
            }
        }
        for chunk in values.chunks(1000) {
            let q = format!(
                "INSERT INTO voipc_archive (channel, thread, dc_id, author_dc_id, author_name, body, import_id) VALUES {}",
                chunk.join(",")
            );
            sql(&state, &q).await;
        }
        want_flow.reverse();
        want_threads.sort_by_key(|(t, id)| (std::cmp::Reverse(*t), std::cmp::Reverse(*id)));
        let want: Vec<String> = want_flow
            .iter()
            .map(|id| id.to_string())
            .chain(want_threads.iter().map(|(_, id)| id.to_string()))
            .collect();
        assert!(want.len() > 50, "more than one answer holds");

        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 9, id).await;
        let (mut got, mut from, mut stretches, mut scanned) = (Vec::new(), String::new(), 0, 0);
        loop {
            let (rows, next, looked) = searched(&mut bea, id, "needle", &from).await;
            got.extend(rows.into_iter().map(|r| r.id));
            stretches += 1;
            scanned += looked;
            if next.is_empty() {
                break;
            }
            from = next;
            // One a second is what the budget refills at; the pane does the same
            state.sessions.iter_mut().for_each(|mut s| {
                s.archive_search_rate = voipc_relay_rate::RateLimiter::new(10.0, 1.0)
            });
        }
        assert_eq!(got, want);
        assert!(stretches > 1);
        assert!(scanned >= 3500, "it looked at the rows: {scanned}");
    }

    #[tokio::test]
    async fn search_never_finds_a_hidden_or_erased_row_and_an_author_finds_their_own() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = text_rows(&[
            (100, 7, "needle hidden"),
            (101, 8, "needle erased"),
            (102, 9, "needle plain"),
        ]);
        acked(&mut ann, run, 601, None, 102, rows).await;
        wish(&state, 7, 0, i64::MAX, false).await;
        wish(&state, 8, 0, i64::MAX, true).await;
        let id = lounge(&state).await;
        let mut cal = standing(&state, "cal", 500, id).await;
        assert_eq!(found(&mut cal, id, "needle").await, ["needle plain"]);
        enter(&mut ann, id).await;
        assert_eq!(
            found(&mut ann, id, "needle").await,
            ["needle plain"],
            "`*` too"
        );
        let mut hid = standing(&state, "hid", 7, id).await;
        let (rows, ..) = searched(&mut hid, id, "needle", "").await;
        let got: Vec<_> = rows
            .iter()
            .map(|r| (r.body.as_str(), r.hidden, r.mine))
            .collect();
        assert_eq!(
            got,
            [
                ("needle plain", false, false),
                ("needle hidden", true, true)
            ]
        );
        let mut era = standing(&state, "era", 8, id).await;
        assert_eq!(
            found(&mut era, id, "needle").await,
            ["needle plain"],
            "even to them"
        );
    }

    /// Budget injected, so no sleeping: each limit stops it, and carrying on from where it
    /// said finds the rest and nothing twice.
    #[tokio::test]
    async fn search_stops_at_its_budget_and_carries_on() {
        use crate::accounts::archive::{scan, Budget, SearchAt, Viewer};
        use std::time::{Duration, Instant};
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (_ann, _, _) = filing(&state).await;
        seed(&state, 601, 0, 1000, 5000, 7).await;
        seed(&state, 601, 70, 9000, 3, 7).await;
        let words = vec!["row".to_string()];
        let viewer = Viewer {
            ids: vec![],
            star: false,
        };
        let relay = relay_of(&state);
        let later = Instant::now() + Duration::from_secs(600);
        let flow = SearchAt::Flow(i64::MAX);

        // The clock: past it, one chunk and no more
        let budget = Budget {
            hits: 1 << 20,
            bytes: 1 << 30,
            until: Instant::now(),
        };
        let (rows, next, scanned) = scan(relay, 601, &words, &viewer, flow, budget)
            .await
            .unwrap();
        assert_eq!((rows.len(), scanned), (2000, 2000));
        let next = next.expect("not at the end");
        assert_eq!(next, SearchAt::Flow(4000));

        // Hits
        let budget = Budget {
            hits: 3,
            bytes: 1 << 30,
            until: later,
        };
        let (rows, stopped, scanned) = scan(relay, 601, &words, &viewer, next, budget)
            .await
            .unwrap();
        let ids: Vec<_> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["3999", "3998", "3997"]);
        assert_eq!((scanned, stopped), (3, Some(SearchAt::Flow(3997))));

        // Bytes: the row that would not fit is the next stretch's first
        let budget = Budget {
            hits: 1 << 20,
            bytes: 1,
            until: later,
        };
        let (rows, stopped, _) = scan(relay, 601, &words, &viewer, SearchAt::Flow(3997), budget)
            .await
            .unwrap();
        assert_eq!(rows[0].id, "3996");
        assert_eq!(rows.len(), 1, "the first always goes");
        assert_eq!(stopped, Some(SearchAt::Flow(3996)));

        // All of what is left: the flow's end, the thread, the channel's end
        let budget = Budget {
            hits: 1 << 20,
            bytes: 1 << 30,
            until: later,
        };
        let (rows, stopped, _) = scan(relay, 601, &words, &viewer, SearchAt::Flow(3996), budget)
            .await
            .unwrap();
        assert_eq!(rows.len(), 2996 + 3);
        assert_eq!(rows.last().unwrap().id, "9000");
        assert_eq!(rows.last().unwrap().thread, "70");
        assert_eq!(stopped, None);
    }

    #[tokio::test]
    async fn too_many_searches_are_refused_and_two_at_once_is_the_most() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (_ann, _, _) = filing(&state).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 9, id).await;
        let relay = relay_of(&state);
        {
            let _one = relay.archive_searches.try_acquire().unwrap();
            let _two = relay.archive_searches.try_acquire().unwrap();
            let req = AccountRequest::ArchiveSearch {
                channel_id: id,
                query: "word".into(),
                from: String::new(),
            };
            let r = asks(&mut bea, req).await;
            assert!(refusal_of(&r).contains("busy"), "{r:?}");
        }
        // The control: free again, it answers. Past its budget the same person is told so
        let mut told = 0;
        for _ in 0..12 {
            let req = AccountRequest::ArchiveSearch {
                channel_id: id,
                query: "word".into(),
                from: String::new(),
            };
            if let AccountReply::Error { reason, .. } = asks(&mut bea, req).await {
                assert!(reason.contains("Too many"), "{reason}");
                told += 1;
            }
        }
        assert!((1..12).contains(&told), "{told}");
    }

    #[tokio::test]
    async fn what_cannot_be_searched_for_is_refused() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (_ann, _, _) = filing(&state).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 9, id).await;
        let asks_for = |query: String, from: &str| AccountRequest::ArchiveSearch {
            channel_id: id,
            query,
            from: from.into(),
        };
        for query in [
            String::new(),
            "   ".into(),
            "\u{301}".into(),
            "x".repeat(201),
            "a b c d e f g h i".into(),
        ] {
            let r = asks(&mut bea, asks_for(query.clone(), "")).await;
            assert!(refusal_of(&r).contains("eight words"), "{query:?}: {r:?}");
        }
        let r = asks(&mut bea, asks_for("word".into(), "nowhere")).await;
        assert!(refusal_of(&r).contains("stopped"));
        let (rows, next, _) = searched(&mut bea, id, "a b c d e f g h", "").await;
        assert!(rows.is_empty() && next.is_empty());
    }

    #[tokio::test]
    async fn not_standing_in_it_searches_nothing() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "needle")]).await;
        let id = lounge(&state).await;
        let (mut bea, _) = register(&state, "bea").await;
        let req = AccountRequest::ArchiveSearch {
            channel_id: id,
            query: "needle".into(),
            from: String::new(),
        };
        assert_eq!(refusal_of(&asks(&mut bea, req).await), JOIN);
    }

    /// Who opens what, and what they look for, is new knowledge for the relay. Not a line
    /// of it reaches a log, at any level, on the way that works or the way that fails.
    /// Asked once at connect, so opening a channel sends nothing. A channel with no rows, or
    /// one this session does not stand in, is not named.
    #[tokio::test]
    async fn a_connect_learns_which_of_its_channels_hold_an_archive() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hello")]).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 7, id).await;
        let plain = create(&mut bea, "plain", true).await;
        let names = |r: AccountReply| match r {
            AccountReply::ArchiveChannels { channels } => channels,
            other => panic!("{other:?}"),
        };
        let got = asks(&mut bea, AccountRequest::ArchiveChannels).await;
        assert_eq!(names(got), [id]);
        assert!(state.channels.read().await[&plain]
            .members
            .contains(state.username_to_session.get("bea").unwrap().value()));
        let (mut cid, _) = register(&state, "cid").await;
        let got = asks(&mut cid, AccountRequest::ArchiveChannels).await;
        assert!(names(got).is_empty(), "not in the channel");
    }

    /// Everybody online asks as an import ends. A read from before its rows must not answer.
    #[tokio::test]
    async fn an_imports_end_drops_what_the_list_read() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 7, id).await;
        let names = |r: AccountReply| match r {
            AccountReply::ArchiveChannels { channels } => channels,
            other => panic!("{other:?}"),
        };
        let got = asks(&mut bea, AccountRequest::ArchiveChannels).await;
        assert!(names(got).is_empty(), "no rows yet");
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hello")]).await;
        let got = asks(&mut bea, AccountRequest::ArchiveChannels).await;
        assert!(names(got).is_empty(), "the read holds for a while");
        end(&mut ann, run).await;
        let got = asks(&mut bea, AccountRequest::ArchiveChannels).await;
        assert_eq!(names(got), [id]);
    }

    #[tokio::test]
    async fn who_reads_and_what_they_search_for_reach_no_log() {
        use std::io::Write;
        use tracing_subscriber::fmt::MakeWriter;
        #[derive(Clone, Default)]
        struct Lines(Arc<Mutex<Vec<u8>>>);
        impl Write for Lines {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> MakeWriter<'a> for Lines {
            type Writer = Lines;
            fn make_writer(&'a self) -> Lines {
                self.clone()
            }
        }
        let lines = Lines::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(lines.clone())
            .finish();
        let _on = tracing::subscriber::set_default(subscriber);

        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = vec![a_row(100, 7, "plugh the secret word")];
        acked(&mut ann, run, 601, None, 100, rows).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 7, id).await;
        assert_eq!(reads(&mut bea, id).await.len(), 1);
        assert_eq!(found(&mut bea, id, "plugh").await.len(), 1);
        // Refused for where it starts, and past its budget, which formats the whole request
        for _ in 0..12 {
            let req = AccountRequest::ArchiveSearch {
                channel_id: id,
                query: "xyzzyword".into(),
                from: "nowhere".into(),
            };
            asks(&mut bea, req).await;
        }
        mine_done(&mut bea, ArchiveAction::Hide, one_row(id, 100)).await;
        sql(&state, "DROP TABLE voipc_archive").await;
        let r = asks(&mut bea, fetch_of(id, "")).await;
        assert!(refusal_of(&r).contains("could not be read"), "{r:?}");
        state.sessions.iter_mut().for_each(|mut s| {
            s.archive_search_rate = voipc_relay_rate::RateLimiter::new(10.0, 1.0)
        });
        let req = AccountRequest::ArchiveSearch {
            channel_id: id,
            query: "xyzzyword".into(),
            from: String::new(),
        };
        let r = asks(&mut bea, req).await;
        assert!(refusal_of(&r).contains("could not be read"), "{r:?}");

        let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        for word in [
            "xyzzyword",
            "plugh",
            "ArchiveSearch {",
            "ArchiveFetch {",
            "ArchiveMine {",
            "secret word",
        ] {
            assert!(!text.contains(word), "{word} is in the log: {text}");
        }
        // The control: this is a log that hears things, a failed read among them
        assert!(text.contains("ArchiveFetch"), "{text}");
        tracing::warn!("xyzzyword");
        let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        assert!(text.contains("xyzzyword"));
    }

    // ── Someone's own rows ──

    async fn mine(c: &mut Client, action: ArchiveAction, scope: ArchiveScope) -> AccountReply {
        asks(c, AccountRequest::ArchiveMine { action, scope }).await
    }

    async fn mine_done(c: &mut Client, action: ArchiveAction, scope: ArchiveScope) -> u64 {
        match mine(c, action, scope).await {
            AccountReply::ArchiveMineDone { rows, action: said } => {
                assert_eq!(said, action);
                rows
            }
            other => panic!("{other:?}"),
        }
    }

    fn one_row(channel_id: ChannelId, id: u64) -> ArchiveScope {
        ArchiveScope::Message {
            channel_id,
            id: id.to_string(),
        }
    }

    #[tokio::test]
    async fn only_the_author_gets_a_hidden_row() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = text_rows(&[(100, 7, "bea's"), (101, 8, "another's")]);
        acked(&mut ann, run, 601, None, 101, rows).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 7, id).await;
        let mut cal = standing(&state, "cal", 500, id).await;
        enter(&mut ann, id).await;

        let (rows, _) = page(&mut bea, id, "").await;
        let got: Vec<_> = rows.iter().map(|r| (r.body.as_str(), r.mine)).collect();
        assert_eq!(got, [("another's", false), ("bea's", true)]);
        let done = mine_done(&mut bea, ArchiveAction::Hide, one_row(id, 100)).await;
        assert_eq!(done, 1);

        assert_eq!(reads(&mut cal, id).await, ["another's"]);
        assert_eq!(reads(&mut ann, id).await, ["another's"], "not `*` either");
        let (rows, _) = page(&mut bea, id, "").await;
        assert!(rows[1].hidden && rows[1].mine, "{rows:?}");
        assert_eq!(rows_here(&state).await, 2, "hidden, not gone");
        assert_eq!(tidied(&state).await, 0, "and the worker leaves it");

        mine_done(&mut bea, ArchiveAction::Show, one_row(id, 100)).await;
        assert_eq!(reads(&mut cal, id).await, ["another's", "bea's"]);
    }

    #[tokio::test]
    async fn a_hide_never_softens_a_delete() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "bea's")]).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 7, id).await;
        mine_done(&mut bea, ArchiveAction::Delete, one_row(id, 100)).await;
        mine_done(&mut bea, ArchiveAction::Hide, one_row(id, 100)).await;
        mine_done(&mut bea, ArchiveAction::Show, one_row(id, 100)).await;
        assert!(reads(&mut bea, id).await.is_empty(), "gone for her as well");
        let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive_wishes WHERE erase = TRUE";
        assert_eq!(count(&state, q).await, 1);
    }

    #[tokio::test]
    async fn a_delete_stops_at_once_before_the_worker_runs_and_tidy_takes_the_rows() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = text_rows(&[(100, 7, "needle bea's"), (101, 8, "needle another's")]);
        acked(&mut ann, run, 601, None, 101, rows).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 7, id).await;
        let mut cal = standing(&state, "cal", 500, id).await;
        assert!(!kicked(relay_of(&state)), "no kick yet");
        let n = mine_done(&mut bea, ArchiveAction::Count, ArchiveScope::Everything).await;
        assert_eq!(n, 1);
        assert!(
            !kicked(relay_of(&state)),
            "a count asks nothing of the worker"
        );
        let n = mine_done(&mut bea, ArchiveAction::Delete, ArchiveScope::Everything).await;
        assert_eq!(n, 1);
        assert!(kicked(relay_of(&state)), "the worker is told");

        // Nobody has run the worker
        assert_eq!(rows_here(&state).await, 2);
        assert_eq!(reads(&mut cal, id).await, ["needle another's"]);
        assert_eq!(found(&mut cal, id, "needle").await, ["needle another's"]);

        assert_eq!(tidied(&state).await, 1);
        assert_eq!(rows_here(&state).await, 1);
        assert!(row_at(&state, 601, 0, 100).await.is_none());
        assert!(row_at(&state, 601, 0, 101).await.is_some());
    }

    /// The count a person reads straight after "Delete all": the worker has not been yet.
    #[tokio::test]
    async fn a_count_reads_none_after_delete_all_before_the_worker_runs() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = text_rows(&[(100, 7, "bea's"), (101, 7, "bea's too"), (102, 8, "cal's")]);
        acked(&mut ann, run, 601, None, 102, rows).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 7, id).await;
        let mut cal = standing(&state, "cal", 8, id).await;
        let count_of = async |c: &mut Client| {
            mine_done(c, ArchiveAction::Count, ArchiveScope::Everything).await
        };
        assert_eq!(count_of(&mut bea).await, 2);

        // Neither a hide of all of it nor one row's delete empties the count
        mine_done(&mut bea, ArchiveAction::Hide, ArchiveScope::Everything).await;
        assert_eq!(count_of(&mut bea).await, 2);
        mine_done(&mut bea, ArchiveAction::Show, ArchiveScope::Everything).await;
        mine_done(&mut bea, ArchiveAction::Delete, one_row(id, 100)).await;
        assert_eq!(rows_here(&state).await, 3, "the worker has not been");
        assert_eq!(count_of(&mut bea).await, 2);

        assert_eq!(
            mine_done(&mut bea, ArchiveAction::Delete, ArchiveScope::Everything).await,
            2,
            "what it covers, for the toast"
        );
        assert_eq!(rows_here(&state).await, 3, "the worker has not been");
        assert_eq!(count_of(&mut bea).await, 0);
        // The control: the same table, by someone else
        assert_eq!(count_of(&mut cal).await, 1);
        assert_eq!(tidied(&state).await, 2);
        assert_eq!(count_of(&mut bea).await, 0);
    }

    /// Stopped in its third batch: two have gone for good, so each is its own transaction,
    /// and the next pass takes the rest.
    #[tokio::test]
    async fn a_worker_stopped_midway_finishes_next_time() {
        use crate::accounts::archive::{tidy, BATCH};
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (_ann, _, _) = filing(&state).await;
        let n = 2 * BATCH + 100;
        seed(&state, 601, 0, 1000, n, 7).await;
        seed(&state, 601, 0, 1000 + n, 3, 8).await;
        wish(&state, 7, 0, i64::MAX, true).await;
        let stop = format!(
            "CREATE TRIGGER stop_it BEFORE DELETE ON voipc_archive WHEN OLD.dc_id = {}
                 BEGIN SELECT RAISE(ABORT, 'stopped'); END",
            1000 + n - 1
        );
        sql(&state, &stop).await;
        assert!(tidy(&state, relay_of(&state)).await.is_err());
        assert_eq!(rows_here(&state).await, n - 2 * BATCH + 3);
        sql(&state, "DROP TRIGGER stop_it").await;
        assert_eq!(tidied(&state).await, (n - 2 * BATCH) as u64);
        assert_eq!(rows_here(&state).await, 3, "and only theirs");
    }

    #[tokio::test]
    async fn someone_elses_row_cannot_be_hidden_or_deleted() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = text_rows(&[(100, 8, "another's"), (101, 7, "bea's")]);
        acked(&mut ann, run, 601, None, 101, rows).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 7, id).await;
        let mut cal = standing(&state, "cal", 500, id).await;
        assert_eq!(
            mine_done(&mut bea, ArchiveAction::Delete, one_row(id, 100)).await,
            0
        );
        assert_eq!(
            mine_done(&mut bea, ArchiveAction::Hide, one_row(id, 100)).await,
            0
        );
        tidied(&state).await;
        assert_eq!(reads(&mut cal, id).await, ["bea's", "another's"]);
    }

    /// A name is what the importer sent; only a Discord id is who someone is.
    #[tokio::test]
    async fn the_same_name_is_not_the_same_person() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let row = ImportMessage {
            author_name: "bea".into(),
            ..a_row(100, 8, "says bea")
        };
        acked(&mut ann, run, 601, None, 100, vec![row]).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 7, id).await;
        let (rows, _) = page(&mut bea, id, "").await;
        assert!(!rows[0].mine);
        assert_eq!(
            mine_done(&mut bea, ArchiveAction::Count, ArchiveScope::Everything).await,
            0
        );
    }

    #[tokio::test]
    async fn no_linked_discord_no_rows() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (_ann, _, _) = filing(&state).await;
        let id = lounge(&state).await;
        let (mut bea, _) = register(&state, "bea").await;
        enter(&mut bea, id).await;
        for action in [
            ArchiveAction::Count,
            ArchiveAction::Hide,
            ArchiveAction::Show,
            ArchiveAction::Delete,
        ] {
            let r = mine(&mut bea, action, ArchiveScope::Everything).await;
            assert!(refusal_of(&r).contains("Link your Discord"), "{r:?}");
        }
        let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive_wishes";
        assert_eq!(count(&state, q).await, 0);
    }

    /// Someone who lost a channel can still erase what they wrote in it; only that wide.
    #[tokio::test]
    async fn everything_reaches_a_channel_behind_a_lost_gate() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "bea's")]).await;
        let id = lounge(&state).await;
        let (mut bea, info) = register(&state, "bea").await;
        link_directly(&state, AccountId(info.id), "7").await;
        let r = mine(&mut bea, ArchiveAction::Delete, one_row(id, 100)).await;
        assert_eq!(refusal_of(&r), JOIN);
        let channel = ArchiveScope::Channel { channel_id: id };
        let r = mine(&mut bea, ArchiveAction::Delete, channel).await;
        assert_eq!(refusal_of(&r), JOIN);
        assert_eq!(tidied(&state).await, 0);
        assert_eq!(
            mine_done(&mut bea, ArchiveAction::Delete, ArchiveScope::Everything).await,
            1
        );
        assert_eq!(tidied(&state).await, 1);
    }

    #[tokio::test]
    async fn a_row_under_a_wider_hide_is_not_shown_alone() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "bea's")]).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 7, id).await;
        let mut cal = standing(&state, "cal", 500, id).await;
        let channel = ArchiveScope::Channel { channel_id: id };
        mine_done(&mut bea, ArchiveAction::Hide, channel.clone()).await;
        let r = mine(&mut bea, ArchiveAction::Show, one_row(id, 100)).await;
        assert!(refusal_of(&r).contains("Show those first"), "{r:?}");
        assert!(reads(&mut cal, id).await.is_empty());
        mine_done(&mut bea, ArchiveAction::Show, channel.clone()).await;
        assert_eq!(reads(&mut cal, id).await, ["bea's"]);
        // Show all takes every hide of theirs, whatever scope made it
        mine_done(&mut bea, ArchiveAction::Hide, one_row(id, 100)).await;
        mine_done(&mut bea, ArchiveAction::Hide, channel).await;
        mine_done(&mut bea, ArchiveAction::Hide, ArchiveScope::Everything).await;
        mine_done(&mut bea, ArchiveAction::Show, ArchiveScope::Everything).await;
        assert_eq!(reads(&mut cal, id).await, ["bea's"]);
    }

    #[tokio::test]
    async fn a_thousand_wishes_then_only_everything() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (_ann, _, _) = filing(&state).await;
        let q = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 1000)
                 INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at)
                 SELECT 7, 601, i, i, FALSE, 1 FROM s";
        sql(&state, q).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 7, id).await;
        for action in [ArchiveAction::Hide, ArchiveAction::Delete] {
            let r = mine(&mut bea, action, one_row(id, 5000)).await;
            assert!(refusal_of(&r).contains("everything of yours"), "{r:?}");
        }
        mine_done(&mut bea, ArchiveAction::Delete, ArchiveScope::Everything).await;
        // Someone else is not held by hers
        let mut cal = standing(&state, "cal", 8, id).await;
        mine_done(&mut cal, ArchiveAction::Hide, one_row(id, 5000)).await;
    }

    // ── What an operator takes ──

    #[tokio::test]
    async fn an_operator_deletes_by_author_with_a_code_and_a_nameless_row() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = text_rows(&[
            (100, 7, "theirs"),
            (101, 7, "theirs too"),
            (102, 8, "another's"),
        ]);
        acked(&mut ann, run, 601, None, 102, rows).await;
        let (mut boss, _, secret) = admin_account(&state, "boss").await;
        let step = || AdminOp::ArchiveDelete {
            target: ArchiveTarget::Author { id: "7".into() },
        };
        let (mut ban, _, ban_secret) = holder(&state, "ban", &["voipc:ban", "voipc:modlog"]).await;
        let r = op(&mut ban, step(), Some(code(&ban_secret))).await;
        assert!(refusal_of(&r).contains("Only an admin"), "{r:?}");
        let r = op(&mut boss, step(), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::StepUp)),
            "{r:?}"
        );
        assert_eq!(tidied(&state).await, 0, "nothing without the code");

        let r = op(&mut boss, step(), Some(code(&secret))).await;
        assert!(
            matches!(
                r,
                AccountReply::Admin(AdminReply::ArchiveDeleted { rows: 2 })
            ),
            "{r:?}"
        );
        assert!(kicked(relay_of(&state)));
        let rows = modlog(&mut boss).await;
        assert_eq!(
            (
                rows[0].action.as_str(),
                rows[0].target.as_str(),
                rows[0].detail.as_str()
            ),
            ("archive_delete", "", "2 imported posts")
        );
        assert_eq!(tidied(&state).await, 2);
        assert!(row_at(&state, 601, 0, 102).await.is_some());

        // No id of nobody: 0 would be a wish about whoever wrote anything
        for id in ["0", "", "-1", "18446744073709551615", "x"] {
            let bad = AdminOp::ArchiveDelete {
                target: ArchiveTarget::Author { id: id.into() },
            };
            let r = op(&mut boss, bad, None).await;
            assert!(refusal_of(&r).contains("Discord id"), "{id}: {r:?}");
        }
    }

    /// No row, no step: the log says everything that went.
    #[tokio::test]
    async fn what_cannot_be_kept_deletes_nothing() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "theirs")]).await;
        sql(
            &state,
            "CREATE TRIGGER stop_it BEFORE INSERT ON voipc_modlog BEGIN SELECT RAISE(ABORT, 'stopped'); END",
        )
        .await;
        let step = AdminOp::ArchiveDelete {
            target: ArchiveTarget::Author { id: "7".into() },
        };
        let r = op(&mut ann, step, None).await;
        assert!(refusal_of(&r).contains("could not be kept"), "{r:?}");
        let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive_wishes";
        assert_eq!(count(&state, q).await, 0);
        let wishes = relay_of(&state).wishes();
        use crate::accounts::archive::{verdict, Verdict};
        assert_eq!(verdict(&wishes, Some(7), 601, 100), Verdict::Shown);
    }

    #[tokio::test]
    async fn one_message_of_an_anonymised_author_can_go() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = vec![
            ImportMessage {
                author: None,
                author_name: "Former member".into(),
                ..a_row(100, 1, "doxxes someone")
            },
            ImportMessage {
                author: None,
                author_name: "Former member".into(),
                ..a_row(101, 1, "harmless")
            },
            a_row(102, 7, "named"),
        ];
        acked(&mut ann, run, 601, None, 102, rows).await;
        let id = lounge(&state).await;
        let step = AdminOp::ArchiveDelete {
            target: ArchiveTarget::Message {
                channel_id: id,
                id: "100".into(),
            },
        };
        let r = op(&mut ann, step, None).await;
        assert!(
            matches!(
                r,
                AccountReply::Admin(AdminReply::ArchiveDeleted { rows: 1 })
            ),
            "{r:?}"
        );
        let rows = modlog(&mut ann).await;
        assert_eq!(
            (rows[0].detail.as_str(), rows[0].target.as_str()),
            ("one imported post", "")
        );
        let mut bea = standing(&state, "bea", 9, id).await;
        assert_eq!(reads(&mut bea, id).await, ["named", "harmless"]);
        assert_eq!(tidied(&state).await, 1);
        assert_eq!(rows_here(&state).await, 2);

        let bad = AdminOp::ArchiveDelete {
            target: ArchiveTarget::Message {
                channel_id: 9_999,
                id: "100".into(),
            },
        };
        let r = op(&mut ann, bad, None).await;
        assert!(refusal_of(&r).contains("nothing from Discord"), "{r:?}");
    }

    /// A wish keyed 0 means whoever wrote it. An id of 0 must never get there.
    #[tokio::test]
    async fn an_excluded_id_of_0_erases_nobody() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        sql(
            &state,
            "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) VALUES (0, TRUE, TRUE, 1)",
        )
        .await;
        crate::accounts::archive::load(relay_of(&state))
            .await
            .unwrap();
        let wishes = relay_of(&state).wishes();
        use crate::accounts::archive::{verdict, Verdict};
        assert_eq!(verdict(&wishes, Some(7), 601, 100), Verdict::Shown);
        assert_eq!(verdict(&wishes, None, 601, 100), Verdict::Shown);
    }

    // ── A ban's removal ──

    fn at_ms(ms: i64) -> u64 {
        discord::snowflake_floor(ms) as u64
    }

    fn now_ms() -> i64 {
        l4f_accounts::util::now() * 1000
    }

    async fn banned_and_removed(
        state: &Arc<ServerState>,
        c: &mut Client,
        info: &AccountInfo,
        name: &str,
        window_secs: u32,
    ) {
        crate::bans::add(
            state,
            crate::bans::Target::Account(info.id),
            name,
            "selling pills",
            "someone",
            None,
        )
        .await
        .unwrap();
        let step = AdminOp::RemovePosts {
            name: name.into(),
            window_secs,
        };
        let r = op(c, step, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PostsRemoved { .. })),
            "{r:?}"
        );
    }

    /// By when it was written: filed a minute ago makes no difference to something old.
    #[tokio::test]
    async fn a_bans_removal_takes_imported_rows_in_its_span_by_message_time() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let (recent, old) = (at_ms(now_ms() - 600_000), at_ms(now_ms() - 7_200_000));
        let rows = vec![
            a_row(old, 7, "old"),
            a_row(recent, 7, "recent"),
            a_row(recent + 1, 8, "another's"),
        ];
        acked(&mut ann, run, 601, None, recent + 1, rows).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 9, id).await;
        let (_dan, dan) = register(&state, "dan").await;
        link_directly(&state, AccountId(dan.id), "7").await;
        while kicked(relay_of(&state)) {}
        banned_and_removed(&state, &mut ann, &dan, "dan", 3600).await;
        assert!(kicked(relay_of(&state)));

        // Before the worker, for everyone, and the row says how many
        assert_eq!(reads(&mut bea, id).await, ["another's", "old"]);
        let rows = modlog(&mut ann).await;
        let row = rows.iter().find(|r| r.action == "remove_posts").unwrap();
        assert_eq!(row.detail, "0 kept messages, last hour, 1 imported");
        assert_eq!(tidied(&state).await, 1);
        assert_eq!(rows_here(&state).await, 2);
    }

    #[tokio::test]
    async fn everything_takes_all_of_it() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let (recent, old) = (at_ms(now_ms() - 600_000), at_ms(now_ms() - 7_200_000));
        let rows = vec![
            a_row(old, 7, "old"),
            a_row(recent, 7, "recent"),
            a_row(recent + 1, 8, "another's"),
        ];
        acked(&mut ann, run, 601, None, recent + 1, rows).await;
        let (_dan, dan) = register(&state, "dan").await;
        link_directly(&state, AccountId(dan.id), "7").await;
        banned_and_removed(&state, &mut ann, &dan, "dan", 0).await;
        assert_eq!(tidied(&state).await, 2);
        assert_eq!(rows_here(&state).await, 1);
        let rows = modlog(&mut ann).await;
        let row = rows.iter().find(|r| r.action == "remove_posts").unwrap();
        assert_eq!(row.detail, "0 kept messages, everything kept, 2 imported");
        // And what a later run sends of theirs goes the same way
        let later = at_ms(now_ms() + 60_000);
        let frame = vec![a_row(later, 7, "later")];
        assert_eq!(acked(&mut ann, run, 601, None, later, frame).await, (0, 1));
    }

    /// A guest has no account, so no Discord; a name behind a pseudonym resolves to none.
    #[tokio::test]
    async fn a_guest_or_a_pseudonym_takes_nothing() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "theirs")]).await;
        crate::bans::add(
            &state,
            crate::bans::Target::Addr("203.0.113.9".parse().unwrap()),
            "Guest-1234",
            "selling pills",
            "someone",
            None,
        )
        .await
        .unwrap();
        let step = AdminOp::RemovePosts {
            name: "Guest-1234".into(),
            window_secs: 3600,
        };
        let r = op(&mut ann, step, None).await;
        assert!(
            matches!(
                r,
                AccountReply::Admin(AdminReply::PostsRemoved { entries: 0, .. })
            ),
            "{r:?}"
        );
        let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive_wishes";
        assert_eq!(count(&state, q).await, 0);
        let rows = modlog(&mut ann).await;
        assert_eq!(rows[0].detail, "0 kept messages, last hour");
    }

    /// A count beside a pseudonym says something about who it is. The wish still holds.
    #[tokio::test]
    async fn a_pseudonyms_row_holds_no_count() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let recent = at_ms(now_ms() - 600_000);
        acked(
            &mut ann,
            run,
            601,
            None,
            recent,
            vec![a_row(recent, 7, "theirs")],
        )
        .await;
        let (_dan, dan) = register(&state, "dan").await;
        link_directly(&state, AccountId(dan.id), "7").await;
        crate::bans::add_as(
            &state,
            crate::bans::Target::Account(dan.id),
            "dan",
            Some("Guest-1234"),
            "selling pills",
            "someone",
            None,
        )
        .await
        .unwrap();
        let step = AdminOp::RemovePosts {
            name: "dan".into(),
            window_secs: 3600,
        };
        let r = op(&mut ann, step, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PostsRemoved { .. })),
            "{r:?}"
        );
        let rows = modlog(&mut ann).await;
        let row = rows.iter().find(|r| r.action == "remove_posts").unwrap();
        assert_eq!(row.target, "Guest-1234");
        assert_eq!(row.detail, "0 kept messages, last hour");
        assert_eq!(
            tidied(&state).await,
            1,
            "it went, and nobody can count it there"
        );
    }

    // ── Channels and accounts that go, and time ──

    #[tokio::test]
    async fn deleting_a_channel_takes_its_archive() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        assert!(channels(&mut ann, run, vec![a_channel(602, "other")])
            .await
            .is_empty());
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "goes")]).await;
        acked(&mut ann, run, 602, None, 101, vec![a_row(101, 7, "stays")]).await;
        let id = lounge(&state).await;
        assert!(!kicked(relay_of(&state)));
        let r = op(&mut ann, AdminOp::ChannelDelete { id }, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ChannelDone { .. })),
            "{r:?}"
        );
        assert!(kicked(relay_of(&state)));
        assert_eq!(tidied(&state).await, 1);
        assert!(row_at(&state, 601, 0, 100).await.is_none());
        assert!(row_at(&state, 602, 0, 101).await.is_some());
    }

    /// Its uid looks like one of ours, and it comes from the file with no row.
    #[tokio::test]
    async fn a_channels_json_channel_with_such_a_uid_is_no_orphan() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let entry = crate::channels::ChannelEntry {
            name: "from-file".into(),
            text: true,
            uid: Some("dc-777".into()),
            ..Default::default()
        };
        let id = state.next_channel_id();
        let channel = crate::state::Channel::from_entry(&entry, id, true, false);
        state.channels.write().await.insert(id, channel);
        seed(&state, 777, 0, 100, 2, 7).await;
        seed(&state, 778, 0, 200, 2, 7).await;
        // And one with a row that a start left out of the list: it is back when there is room
        seed(&state, 779, 0, 300, 2, 7).await;
        let q = "INSERT INTO voipc_channels (conv, position) VALUES ('c:dc-779', 0)";
        sql(&state, q).await;
        assert_eq!(tidied(&state).await, 2, "778 has no channel at all");
        assert_eq!(rows_here(&state).await, 4);
        assert!(row_at(&state, 777, 0, 100).await.is_some());
        assert!(row_at(&state, 779, 0, 300).await.is_some());
    }

    #[tokio::test]
    async fn deleting_an_account_erases_its_rows_and_a_later_link_counts() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let rows = text_rows(&[
            (100, 1001, "dee's"),
            (101, 2002, "wendy's"),
            (102, 3003, "another's"),
        ]);
        acked(&mut ann, run, 601, None, 102, rows).await;
        let id = lounge(&state).await;
        let mut cal = standing(&state, "cal", 500, id).await;

        let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        prove_with_discord(&state, &mut c).await;
        while kicked(relay_of(&state)) {}
        delete_own(&mut c, None).await;
        assert!(kicked(relay_of(&state)));
        assert_eq!(reads(&mut cal, id).await, ["another's", "wendy's"]);

        // Never imported, and linked here later
        let (mut w, _, _) = register_with(&state, "wendy").await;
        let wid = account(&state, "wendy").await.id;
        link_directly(&state, wid, "2002").await;
        delete_own(&mut w, Some((&state, "wendy"))).await;
        assert_eq!(reads(&mut cal, id).await, ["another's"]);

        assert_eq!(tidied(&state).await, 2);
        assert_eq!(rows_here(&state).await, 1);
    }

    /// Nobody asked: an account nobody opened goes, and what they wrote stays history.
    #[tokio::test]
    async fn expiry_does_not_erase_what_a_person_never_asked_about() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        acked(
            &mut ann,
            run,
            601,
            None,
            100,
            vec![a_row(100, 1001, "dee's")],
        )
        .await;
        sql(&state, "UPDATE voipc_placeholders SET imported_at = 1").await;
        let relay = relay_of(&state);
        assert_eq!(crate::accounts::placeholder::sweep(relay).await.unwrap(), 1);
        assert_eq!(excluded_rows(&state).await, 0);
        crate::accounts::archive::load(relay).await.unwrap();
        assert_eq!(tidied(&state).await, 0);
        assert_eq!(rows_here(&state).await, 1);
    }

    #[tokio::test]
    async fn archive_days_0_keeps_everything_and_days_go_by_message_time() {
        let old = at_ms(now_ms() - 40 * 86_400_000);
        let young = at_ms(now_ms() - 86_400_000);
        for (days, left) in [(0, 2), (30, 1)] {
            let (state, _db, _) = relay_then(RegistrationMode::Open, |c, _| {
                c.accounts.archive_days = days
            })
            .await;
            let (mut ann, _, run) = filing(&state).await;
            let rows = vec![a_row(old, 7, "old"), a_row(young, 7, "young")];
            acked(&mut ann, run, 601, None, young, rows).await;
            // Filed just now, both: it goes by when it was written
            tidied(&state).await;
            assert_eq!(rows_here(&state).await, left, "{days} days");
            assert!(row_at(&state, 601, 0, young as i64).await.is_some());
        }
    }

    /// W2-7: a forum post opened before the window with replies inside it. Its opening row
    /// is the only way in to them, so it stays while they do, with none of its old words.
    #[tokio::test]
    async fn a_thread_past_archive_days_keeps_a_way_in_while_its_replies_are_inside() {
        let (state, _db, _) =
            relay_then(RegistrationMode::Open, |c, _| c.accounts.archive_days = 30).await;
        let (mut ann, _, run) = filing(&state).await;
        let (old, dead) = (
            at_ms(now_ms() - 40 * 86_400_000),
            at_ms(now_ms() - 50 * 86_400_000),
        );
        let young = at_ms(now_ms() - 86_400_000);
        let rows = vec![a_row(dead, 7, "dead words"), a_row(old, 7, "old words")];
        acked(&mut ann, run, 601, None, old, rows).await;
        let rows = vec![
            owned(dead, 601, 7, "Dead title", 1),
            owned(old, 601, 7, "Old title", 2),
        ];
        threads(&mut ann, run, rows).await;
        acked(
            &mut ann,
            run,
            601,
            Some(dead),
            dead + 1,
            vec![a_row(dead + 1, 9, "dead reply")],
        )
        .await;
        let rows = vec![a_row(old + 1, 9, "old reply"), a_row(young, 9, "new reply")];
        acked(&mut ann, run, 601, Some(old), young, rows).await;

        assert_eq!(
            tidied(&state).await,
            3,
            "the dead thread whole, and the old reply"
        );
        let row = row_at(&state, 601, 0, old as i64).await.unwrap();
        assert_eq!(row.thread_name.as_deref(), Some("Thread"));
        assert_eq!(
            (row.author, row.name.as_str(), row.body.as_str()),
            (None, "", "")
        );
        assert_eq!(row.replies, 2);
        assert_eq!(
            row_at(&state, 601, old as i64, young as i64)
                .await
                .unwrap()
                .body,
            "new reply"
        );
        assert!(row_at(&state, 601, old as i64, old as i64 + 1)
            .await
            .is_none());
        assert!(row_at(&state, 601, 0, dead as i64).await.is_none());
        assert_eq!(rows_here(&state).await, 2);
        // Settled: the next pass finds nothing, and a delta does not name it again
        assert_eq!(tidied(&state).await, 0);
        threads(&mut ann, run, vec![owned(old, 601, 7, "Old title", 3)]).await;
        let row = row_at(&state, 601, 0, old as i64).await.unwrap();
        assert_eq!(
            (row.thread_name.as_deref(), row.replies),
            (Some("Thread"), 3)
        );
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 9, id).await;
        assert!(found(&mut bea, id, "old").await.is_empty());
    }

    #[tokio::test]
    async fn an_empty_archive_asks_for_nothing_and_nothing_is_lost_by_a_tidy() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        assert_eq!(tidied(&state).await, 0);
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hi")]).await;
        assert_eq!(tidied(&state).await, 0);
        assert_eq!(rows_here(&state).await, 1);
    }

    // ── Leaving someone out ──

    async fn left_out(c: &mut Client, dc_id: &str, on: bool, erase: bool) -> AccountReply {
        let step = AdminOp::MoveExclude {
            dc_id: dc_id.into(),
            on,
            erase,
        };
        op(c, step, None).await
    }

    fn excluded_ids(r: &AccountReply) -> Vec<(String, bool, bool)> {
        match r {
            AccountReply::Admin(AdminReply::MoveExcluded { ids, .. }) => ids
                .iter()
                .map(|(id, own, erase, _)| (id.clone(), *own, *erase))
                .collect(),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn leaving_out_takes_them() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        members(
            &mut ann,
            run,
            vec![member(1001, "dee", &[]), member(1002, "eve", &[])],
        )
        .await;
        let rows = text_rows(&[(100, 1001, "dee's"), (101, 1002, "eve's")]);
        acked(&mut ann, run, 601, None, 101, rows).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 9, id).await;
        let r = left_out(&mut ann, "1001", true, true).await;
        assert_eq!(excluded_ids(&r), [("1001".to_string(), false, true)]);
        // Their account, at once; what they wrote, for everyone at once and then for good
        assert!(relay_of(&state)
            .store()
            .user_by_username("dee")
            .await
            .unwrap()
            .is_none());
        account(&state, "eve").await;
        assert_eq!(reads(&mut bea, id).await, ["eve's"]);
        assert!(kicked(relay_of(&state)));
        assert_eq!(tidied(&state).await, 1);
        assert_eq!(rows_here(&state).await, 1);
        // A delta brings none of it back
        let frame = vec![a_row(100, 1001, "dee's"), a_row(110, 1001, "more")];
        assert_eq!(acked(&mut ann, run, 601, None, 110, frame).await, (0, 2));
        let again = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        assert_eq!((again.left_out, again.made), (1, 0));
    }

    /// While someone links an old account, or a ban was lifted: no account, and their posts
    /// stay through the worker and keep arriving.
    #[tokio::test]
    async fn holding_someone_keeps_their_posts_through_the_worker() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        acked(
            &mut ann,
            run,
            601,
            None,
            100,
            vec![a_row(100, 1001, "dee's")],
        )
        .await;
        let r = left_out(&mut ann, "1001", true, false).await;
        assert_eq!(excluded_ids(&r), [("1001".to_string(), false, false)]);
        assert!(relay_of(&state)
            .store()
            .user_by_username("dee")
            .await
            .unwrap()
            .is_none());
        assert_eq!(tidied(&state).await, 0);
        assert!(row_at(&state, 601, 0, 100).await.is_some());
        let frame = vec![a_row(110, 1001, "more")];
        assert_eq!(acked(&mut ann, run, 601, None, 110, frame).await, (1, 0));
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 9, id).await;
        assert_eq!(reads(&mut bea, id).await, ["more", "dee's"]);

        // They link their old account meanwhile, and are let back in: the next delta
        // finds them by that, and nothing of theirs went
        let (_old, info) = register(&state, "olddee").await;
        link_directly(&state, AccountId(info.id), "1001").await;
        assert!(excluded_ids(&left_out(&mut ann, "1001", false, false).await).is_empty());
        let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        assert_eq!((done.left_out, done.made), (0, 0), "{done:?}");
        assert_eq!(tidied(&state).await, 0);
        assert_eq!(rows_here(&state).await, 2);
    }

    #[tokio::test]
    async fn lifting_a_ban_keeps_their_posts_and_stays_lifted() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        bans(&mut ann, run, &[1003]).await;
        acked(
            &mut ann,
            run,
            601,
            None,
            100,
            vec![a_row(100, 1003, "theirs")],
        )
        .await;
        account(&state, "dc-1003").await;
        let r = left_out(&mut ann, "1003", true, false).await;
        assert_eq!(excluded_ids(&r), [("1003".to_string(), false, false)]);
        assert!(relay_of(&state)
            .store()
            .user_by_username("dc-1003")
            .await
            .unwrap()
            .is_none());
        assert_eq!(tidied(&state).await, 0);
        assert!(row_at(&state, 601, 0, 100).await.is_some());
        // A delta does not ban them again
        assert_eq!(bans(&mut ann, run, &[1003]).await.0, 0);
        assert!(relay_of(&state)
            .store()
            .user_by_username("dc-1003")
            .await
            .unwrap()
            .is_none());
        // Let back in, they may be banned again: their choice is the owner's
        left_out(&mut ann, "1003", false, false).await;
        assert_eq!(bans(&mut ann, run, &[1003]).await.0, 1);
    }

    /// Taken for good means that: new posts come, old ones do not, not even from a run
    /// that starts over.
    #[tokio::test]
    async fn letting_someone_back_in_brings_nothing_back() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let old = at_ms(now_ms() - 86_400_000);
        acked(&mut ann, run, 601, None, old, vec![a_row(old, 1001, "old")]).await;
        left_out(&mut ann, "1001", true, true).await;
        assert_eq!(tidied(&state).await, 1);
        let r = left_out(&mut ann, "1001", false, false).await;
        assert!(excluded_ids(&r).is_empty());
        // Not yet gone would not come back either
        let frame = vec![a_row(old, 1001, "old again")];
        assert_eq!(acked(&mut ann, run, 601, None, old, frame).await, (0, 1));
        let new = at_ms(now_ms() + 60_000);
        let frame = vec![a_row(new, 1001, "new")];
        assert_eq!(acked(&mut ann, run, 601, None, new, frame).await, (1, 0));
        // The control: holding wrote no such thing
        let frame = vec![a_row(old + 1, 1002, "held")];
        left_out(&mut ann, "1002", true, false).await;
        left_out(&mut ann, "1002", false, false).await;
        assert_eq!(
            acked(&mut ann, run, 601, None, old + 1, frame).await,
            (1, 0)
        );
    }

    /// The notice tells members they can ask before the date: no run, no row needed.
    #[tokio::test]
    async fn an_id_left_out_before_any_run_gets_no_account_and_no_rows() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, secret) = admin_account(&state, "ann").await;
        let step = |dc_id: &str| AdminOp::MoveExclude {
            dc_id: dc_id.into(),
            on: true,
            erase: true,
        };
        let r = op(&mut ann, step("1001"), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::StepUp)),
            "{r:?}"
        );
        let r = op(&mut ann, step("1001"), Some(code(&secret))).await;
        assert_eq!(excluded_ids(&r), [("1001".to_string(), false, true)]);
        for bad in ["0", "", "x", "-1", "18446744073709551615"] {
            let r = op(&mut ann, step(bad), None).await;
            assert!(refusal_of(&r).contains("Discord id"), "{bad}");
        }

        let run = begin(&mut ann, &secret).await;
        assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
            .await
            .is_empty());
        let done = members(
            &mut ann,
            run,
            vec![member(1001, "out", &[]), member(1002, "next", &[])],
        )
        .await;
        assert_eq!((done.left_out, done.made), (1, 1), "{done:?}");
        assert!(relay_of(&state)
            .store()
            .user_by_username("out")
            .await
            .unwrap()
            .is_none());
        account(&state, "next").await;
        let rows = text_rows(&[(100, 1001, "out's"), (101, 1002, "next's")]);
        assert_eq!(acked(&mut ann, run, 601, None, 101, rows).await, (1, 1));
        assert!(row_at(&state, 601, 0, 100).await.is_none());
        assert!(row_at(&state, 601, 0, 101).await.is_some());
    }

    #[tokio::test]
    async fn excluding_a_claimed_account_is_refused_and_so_is_letting_back_who_deleted_theirs() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        let r = left_out(&mut ann, "1001", true, true).await;
        assert!(refusal_of(&r).contains("opened their account"), "{r:?}");
        account(&state, "dee").await;
        prove_with_discord(&state, &mut c).await;
        delete_own(&mut c, None).await;
        let r = left_out(&mut ann, "1001", false, false).await;
        assert!(refusal_of(&r).contains("nobody can let them back"), "{r:?}");
        // Nothing asked of someone never left out, and no row in the log for it
        let before = modlog(&mut ann).await.len();
        assert!(excluded_ids(&left_out(&mut ann, "4242", false, false).await).len() == 1);
        assert_eq!(modlog(&mut ann).await.len(), before);
    }

    /// A row in the log outlives the person, and the point of being left out is not to be
    /// named: no target, no id.
    #[tokio::test]
    async fn an_excluded_row_names_nobody_in_the_log() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        left_out(&mut ann, "1001", true, false).await;
        left_out(&mut ann, "1001", false, false).await;
        let rows = modlog(&mut ann).await;
        for (row, action) in rows.iter().zip(["import_include", "import_exclude"]) {
            assert_eq!(row.action, action);
            assert_eq!(
                (row.target.as_str(), row.detail.as_str()),
                ("", "one member")
            );
            assert_eq!(row.reason, "");
        }
        let raw = format!("{rows:?}");
        assert!(!raw.contains("1001") && !raw.contains("dee"), "{raw}");
    }

    #[tokio::test]
    async fn excluded_rows_come_in_pages_that_fit() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, _) = admin_account(&state, "ann").await;
        let top = i64::MAX - 5000;
        let q = format!(
            "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i < 1000)
                 INSERT INTO voipc_import_excluded (dc_id, own, erase, at)
                 SELECT {top} + i, TRUE, TRUE, 9000000000000000 FROM s"
        );
        sql(&state, &q).await;
        let r = op(
            &mut ann,
            AdminOp::MoveExcluded {
                after: String::new(),
            },
            None,
        )
        .await;
        let AccountReply::Admin(AdminReply::MoveExcluded { ids, more }) = &r else {
            panic!("{r:?}")
        };
        assert_eq!((ids.len(), *more), (1000, true));
        assert!(
            ids[0].0 == top.to_string(),
            "as text: a JS number would change it"
        );
        let frame = ServerMessage::Account(r.clone());
        voipc_protocol::codec::encode_server_msg(&frame).expect("fits a frame");
        let last = ids.last().unwrap().0.clone();
        let r = op(&mut ann, AdminOp::MoveExcluded { after: last }, None).await;
        let AccountReply::Admin(AdminReply::MoveExcluded { ids, more }) = &r else {
            panic!("{r:?}")
        };
        assert_eq!((ids.len(), *more), (1, false));
    }

    // ── What was private stays narrow ──

    /// Its whole archive goes with it and no later run brings it back, so it takes what
    /// `ArchiveDelete` takes. Asked before the code: nothing asks for what it will refuse.
    #[tokio::test]
    async fn a_channel_holding_an_archive_takes_an_admin_to_delete() {
        const ONLY_AN_ADMIN: &str =
            "This channel holds what came from Discord: only an admin can delete it.";
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
        assert!(categories(&mut ann, run, vec![a_category(801, "Talk")])
            .await
            .is_empty());
        let empty = a_channel(602, "empty");
        let hidden = a_channel(603, "hidden");
        let inside = ImportChannel {
            category: Some(801),
            ..a_channel(604, "inside")
        };
        assert!(channels(&mut ann, run, vec![empty, hidden, inside])
            .await
            .is_empty());
        for channel in [601, 603, 604] {
            let row = a_row(100, 7, "hi");
            let stored = acked(&mut ann, run, channel, None, 100, vec![row]).await;
            assert_eq!(stored, (1, 0));
        }
        let (hidden_id, ..) = live(&state, 603).await.unwrap();
        let gate = ChannelGate {
            groups: strings(&["crew"]),
            speakers: vec![],
        };
        let r = op(
            &mut ann,
            AdminOp::GateSet {
                channel_id: hidden_id,
                gate,
            },
            None,
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );
        let (mut chan, _, secret) = holder(&state, "chan", &["voipc:channels"]).await;
        let delete = |id| AdminOp::ChannelDelete { id };

        let (lounge_id, ..) = live(&state, 601).await.unwrap();
        let r = op(&mut chan, delete(lounge_id), None).await;
        assert_eq!(refusal_of(&r), ONLY_AN_ADMIN);
        assert!(live(&state, 601).await.is_some());
        assert_eq!(tidied(&state).await, 0);
        assert_eq!(rows_here(&state).await, 3);
        assert!(
            !modlog(&mut ann)
                .await
                .iter()
                .any(|m| m.action == "channel_delete"),
            "nothing happened"
        );
        // Behind a gate they do not pass, it answers as one that does not exist
        let behind = op(&mut chan, delete(hidden_id), None).await;
        let random = op(&mut chan, delete(987_654), None).await;
        assert_eq!(refusal_of(&behind), "channel does not exist");
        assert_eq!(refusal_of(&behind), refusal_of(&random));

        // No rows under it: theirs to delete, with a code
        let (empty_id, ..) = live(&state, 602).await.unwrap();
        let r = op(&mut chan, delete(empty_id), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::StepUp)),
            "{r:?}"
        );
        assert!(live(&state, 602).await.is_some());
        let r = op(&mut chan, delete(empty_id), Some(code(&secret))).await;
        saved(&r);
        assert!(live(&state, 602).await.is_none());
        // One made in the app: the same
        let r = op(&mut chan, save_op(None, "made", true, None), None).await;
        let AccountReply::Admin(AdminReply::ChannelDone {
            channel_id: Some(made),
        }) = r
        else {
            panic!("{r:?}")
        };
        saved(&op(&mut chan, delete(made), None).await);

        // Its category going takes nothing from it
        let category = state.layout.read().await.categories[0].id;
        let step = AdminOp::CategoryDelete { id: category };
        saved(&op(&mut chan, step, None).await);
        assert!(live(&state, 604).await.is_some());
        assert_eq!(tidied(&state).await, 0);
        assert_eq!(rows_here(&state).await, 3);

        // `*` may, and then the rows go
        saved(&op(&mut ann, delete(lounge_id), None).await);
        assert!(live(&state, 601).await.is_none());
        assert_eq!(tidied(&state).await, 1);
        assert_eq!(rows_here(&state).await, 2);
    }

    #[tokio::test]
    async fn opening_a_private_archive_takes_an_admin() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(
            &mut ann,
            run,
            vec![role(11, "Crew", 0), role(12, "Core", 0)],
        )
        .await;
        let private = ImportChannel {
            see: ImportGate::Roles(vec![11, 12]),
            ..a_channel(602, "staff")
        };
        assert!(
            channels(&mut ann, run, vec![private, a_channel(603, "open")])
                .await
                .is_empty()
        );
        let staff = live(&state, 602).await.unwrap().0;
        let open = live(&state, 603).await.unwrap().0;
        let (mut chan, info, _) = holder(&state, "chan", &["voipc:channels"]).await;
        give(&state, info.id, "crew", true).await;

        let gate_set = |channel_id, groups: &[&str]| AdminOp::GateSet {
            channel_id,
            gate: ChannelGate {
                groups: strings(groups),
                speakers: vec![],
            },
        };
        let saved_gate = |id, groups: &[&str]| {
            save_op(
                Some(id),
                "staff",
                true,
                Some(ChannelGate {
                    groups: strings(groups),
                    speakers: vec![],
                }),
            )
        };
        // Empty is open, and every account holds `user`: neither is narrower
        for groups in [&[][..], &["user"][..], &["crew", "user"][..]] {
            let r = op(&mut chan, gate_set(staff, groups), None).await;
            assert!(
                refusal_of(&r).contains("only an admin"),
                "{groups:?}: {r:?}"
            );
            let r = op(&mut chan, saved_gate(staff, groups), None).await;
            assert!(
                refusal_of(&r).contains("only an admin"),
                "{groups:?}: {r:?}"
            );
        }
        assert_eq!(gate_of(&state, 602).await.groups, ["core", "crew"]);
        // The speakers are not who reads
        let speakers = AdminOp::GateSet {
            channel_id: staff,
            gate: ChannelGate {
                groups: strings(&["core", "crew"]),
                speakers: strings(&["crew"]),
            },
        };
        let r = op(&mut chan, speakers, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );
        // Taking one group away is narrower, and allowed
        let r = op(&mut chan, gate_set(staff, &["crew"]), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );
        assert_eq!(gate_of(&state, 602).await.groups, ["crew"]);
        // The way back up is not
        let r = op(&mut chan, gate_set(staff, &["core", "crew"]), None).await;
        assert!(refusal_of(&r).contains("only an admin"), "{r:?}");

        // A channel that was open on Discord: the control
        for groups in [&["user"][..], &[][..]] {
            let r = op(&mut chan, gate_set(open, groups), None).await;
            assert!(
                matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
                "{r:?}"
            );
        }

        // `*` may, and then who edits it may close it again, since open was everyone
        let r = op(&mut ann, gate_set(staff, &[]), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );
        let r = op(&mut chan, gate_set(staff, &["crew"]), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );
    }

    // ── Undoing a run ──

    #[derive(Debug, Default, PartialEq)]
    struct UndoneAll {
        calls: u32,
        accounts: u32,
        kept_claimed: u32,
        groups: u32,
        groups_kept: Vec<String>,
        channels: u32,
        emotes: u32,
        archive_rows: u64,
    }

    fn undone(r: AccountReply, all: &mut UndoneAll) -> bool {
        let AccountReply::Admin(AdminReply::ImportUndone {
            more,
            accounts,
            kept_claimed,
            groups,
            groups_kept,
            channels,
            emotes,
            archive_rows,
            ..
        }) = r
        else {
            panic!("{r:?}")
        };
        all.calls += 1;
        all.accounts += accounts;
        all.kept_claimed += kept_claimed;
        all.groups += groups;
        all.groups_kept.extend(groups_kept);
        all.channels += channels;
        all.emotes += emotes;
        all.archive_rows = archive_rows;
        more
    }

    /// Repeated while there is more, as the panel does.
    async fn undo_all(c: &mut Client, run: i64) -> UndoneAll {
        let mut all = UndoneAll::default();
        loop {
            let r = op(c, AdminOp::ImportUndo { run }, None).await;
            if !undone(r, &mut all) {
                return all;
            }
        }
    }

    /// A run with something of everything, and someone who came.
    struct Moved {
        ann: Client,
        secret: Vec<u8>,
        run: i64,
        dee: Client,
    }

    async fn moved(state: &Arc<ServerState>, subject: &Mutex<String>) -> Moved {
        let (mut ann, secret, run) = running(state).await;
        roles(
            &mut ann,
            run,
            vec![role(11, "Crew", 0), role(12, "Mods", discord::KICK_MEMBERS)],
        )
        .await;
        members(
            &mut ann,
            run,
            vec![member(1001, "dee", &[11, 12]), member(1002, "eve", &[11])],
        )
        .await;
        bans(&mut ann, run, &[1003]).await;
        assert!(categories(&mut ann, run, vec![a_category(801, "Talk")])
            .await
            .is_empty());
        let lounge_here = ImportChannel {
            category: Some(801),
            ..a_channel(601, "lounge")
        };
        let staff = ImportChannel {
            see: ImportGate::Roles(vec![12]),
            ..a_channel(602, "staff")
        };
        assert!(channels(&mut ann, run, vec![lounge_here, staff])
            .await
            .is_empty());
        let emote = AdminOp::ImportEmote {
            run,
            dc_id: 701,
            name: "wave".into(),
        };
        op(&mut ann, emote, None).await;
        acked(
            &mut ann,
            run,
            601,
            None,
            101,
            text_rows(&[(100, 1001, "dee's"), (101, 1002, "eve's")]),
        )
        .await;
        acked(
            &mut ann,
            run,
            602,
            None,
            200,
            text_rows(&[(200, 1001, "staff talk")]),
        )
        .await;
        end(&mut ann, run).await;
        let (dee, _) = come(state, subject, 1001, &["dee"]).await.unwrap();
        Moved {
            ann,
            secret,
            run,
            dee,
        }
    }

    fn exists(name: &str) -> String {
        format!("SELECT CAST(COUNT(*) AS BIGINT) FROM acct_users WHERE username = '{name}'")
    }

    #[tokio::test]
    async fn undo_removes_unclaimed_and_groups_and_keeps_claimed() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let mut m = moved(&state, &subject).await;
        let dee_id = account(&state, "dee").await.id;
        let sid = sid_of(&state, dee_id.0);
        let in_lounge = lounge(&state).await;
        enter(&mut m.dee, in_lounge).await;
        assert!(state
            .sessions
            .get(&sid)
            .unwrap()
            .account
            .as_ref()
            .unwrap()
            .standing
            .groups
            .contains(&"crew".to_string()));

        let all = undo_all(&mut m.ann, m.run).await;
        assert_eq!(
            (
                all.accounts,
                all.kept_claimed,
                all.groups,
                all.channels,
                all.archive_rows
            ),
            (2, 1, 2, 2, 3),
            "{all:?}"
        );
        assert!(all.groups_kept.is_empty(), "{all:?}");
        // Someone who came keeps their account, and told what they hold now
        account(&state, "dee").await;
        let held = groups_of(&state, "dee").await;
        assert!(!held.contains(&"crew".to_string()), "{held:?}");
        assert!(!state
            .sessions
            .get(&sid)
            .unwrap()
            .account
            .as_ref()
            .unwrap()
            .standing
            .groups
            .contains(&"crew".to_string()));
        // Nobody else's is left
        for name in ["eve", "dc-1003"] {
            assert_eq!(count(&state, &exists(name)).await, 0, "{name}");
        }
        for g in ["crew", "mods", "mods-power"] {
            assert!(
                relay_of(&state)
                    .store()
                    .role_by_name(g)
                    .await
                    .unwrap()
                    .is_none(),
                "{g}"
            );
        }
        assert!(live(&state, 601).await.is_none() && live(&state, 602).await.is_none());
        assert!(state.layout.read().await.categories.is_empty());
        for table in [
            "voipc_import_groups",
            "voipc_power_waiting",
            "voipc_import_items",
            "voipc_import_cursors",
            "voipc_channels",
            "voipc_gates",
        ] {
            let q = format!("SELECT CAST(COUNT(*) AS BIGINT) FROM {table}");
            assert_eq!(count(&state, &q).await, 0, "{table}");
        }
        // Of the marks, only whoever opened theirs
        let marks = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders";
        assert_eq!(count(&state, marks).await, 1);
        assert!(marked(&state, 1001).await);
        assert!(relay_of(&state).imported_groups.is_empty());
        // Their sitting in the channel ended with it
        let told = m.dee.expect("the channel's end", |msg| {
            matches!(msg, ServerMessage::ChannelDeleted { channel_id } if *channel_id == in_lounge)
        });
        told.await;
        // The worker's part: rows and a mark
        assert_eq!(rows_here(&state).await, 3, "not taken in the read loop");
        assert!(kicked(relay_of(&state)));
        let q = format!("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports WHERE id = {} AND archive_done_at IS NOT NULL", m.run);
        assert_eq!(count(&state, &q).await, 0);
        assert_eq!(tidied(&state).await, 3);
        assert_eq!(count(&state, &q).await, 1);
        // The log says it once, naming nobody
        let rows = modlog(&mut m.ann).await;
        let row = rows.iter().find(|r| r.action == "import_undo").unwrap();
        assert_eq!(row.detail, format!("run {}", m.run));
        assert_eq!(row.target, "");
        assert_eq!(rows.iter().filter(|r| r.action == "import_undo").count(), 1);
        // Nothing was asked to be erased
        assert_eq!(excluded_rows(&state).await, 0);
        let secret = m.secret.clone();
        let run2 = begin(&mut m.ann, &secret).await;
        assert_ne!(run2, m.run);
    }

    #[tokio::test]
    async fn undo_keeps_a_group_another_channel_gates_by_and_names_it() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let mut m = moved(&state, &subject).await;
        let gate = ChannelGate {
            groups: strings(&["crew"]),
            speakers: vec![],
        };
        let r = op(&mut m.ann, save_op(None, "byhand", true, Some(gate)), None).await;
        saved(&r);
        let all = undo_all(&mut m.ann, m.run).await;
        assert_eq!(all.groups_kept, ["crew"]);
        assert_eq!(
            all.groups, 1,
            "mods goes, and it was the only other plain one"
        );
        assert!(relay_of(&state)
            .store()
            .role_by_name("crew")
            .await
            .unwrap()
            .is_some());
        assert!(relay_of(&state)
            .store()
            .role_by_name("mods")
            .await
            .unwrap()
            .is_none());
        // A new run takes it up, and does not make a second beside what the gate names
        tidied(&state).await;
        let secret = m.secret.clone();
        let run = begin(&mut m.ann, &secret).await;
        let done = roles(&mut m.ann, run, vec![role(11, "Crew", 0)]).await;
        assert_eq!((done.made, done.updated), (0, 1));
        assert_eq!(
            relay_of(&state).zero_group_of(11).await.unwrap().as_deref(),
            Some("crew")
        );
    }

    /// Each call does a bounded piece, and the log has one row.
    #[tokio::test]
    async fn undo_comes_in_pieces() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let many: Vec<ImportChannel> = (0..17)
            .map(|i| a_channel(2000 + i, &format!("c{i}")))
            .collect();
        assert!(channels(&mut ann, run, many).await.is_empty());
        for chunk in (0..501u64).collect::<Vec<_>>().chunks(200) {
            let rows = chunk
                .iter()
                .map(|i| member(5000 + i, &format!("m{i}"), &[]))
                .collect();
            let done = members(&mut ann, run, rows).await;
            assert_eq!(done.made as usize, chunk.len());
        }
        end(&mut ann, run).await;
        let step = |c| AdminOp::ImportUndo { run: c };

        let mut all = UndoneAll::default();
        assert!(undone(op(&mut ann, step(run), None).await, &mut all));
        assert_eq!((all.channels, all.accounts), (16, 0), "{all:?}");
        // Marked on the first call: nothing resumes from it, whatever happens next
        assert!(cursors_after(&mut ann, 0).await.0.is_empty());
        assert!(undone(op(&mut ann, step(run), None).await, &mut all));
        assert_eq!((all.channels, all.accounts), (17, 0), "{all:?}");
        assert!(undone(op(&mut ann, step(run), None).await, &mut all));
        assert_eq!(all.accounts, 500, "{all:?}");
        assert!(undone(op(&mut ann, step(run), None).await, &mut all));
        assert_eq!(all.accounts, 501, "{all:?}");
        assert!(!undone(op(&mut ann, step(run), None).await, &mut all));
        assert_eq!(all.calls, 5);
        let rows = modlog(&mut ann).await;
        assert_eq!(rows.iter().filter(|r| r.action == "import_undo").count(), 1);

        // Twice is harmless: nothing more goes, and no second row
        let again = undo_all(&mut ann, run).await;
        assert_eq!(
            again,
            UndoneAll {
                calls: 1,
                ..Default::default()
            }
        );
        let rows = modlog(&mut ann).await;
        assert_eq!(rows.iter().filter(|r| r.action == "import_undo").count(), 1);
    }

    /// The code is asked on any call without a fresh one, and each call asks for `*`.
    #[tokio::test]
    async fn undo_takes_a_code_and_the_preview_does_not() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hi")]).await;
        end(&mut ann, run).await;
        let (mut boss, _, secret) = admin_account(&state, "boss").await;
        let r = op(&mut boss, AdminOp::ImportUndoPreview { run }, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ImportUndoPreview { .. })),
            "{r:?}"
        );
        let r = op(&mut boss, AdminOp::ImportUndo { run }, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::StepUp)),
            "{r:?}"
        );
        let q = format!("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports WHERE id = {run} AND undone_at IS NULL");
        assert_eq!(count(&state, &q).await, 1, "nothing was marked");
        let r = op(&mut boss, AdminOp::ImportUndo { run }, Some(code(&secret))).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ImportUndone { .. })),
            "{r:?}"
        );
        assert_eq!(count(&state, &q).await, 0);
    }

    #[tokio::test]
    async fn undo_keeps_an_in_app_ban() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(
            &mut ann,
            run,
            vec![member(1001, "dee", &[]), member(1002, "eve", &[])],
        )
        .await;
        end(&mut ann, run).await;
        let dee = account(&state, "dee").await.id;
        crate::bans::add(
            &state,
            crate::bans::Target::Account(dee.0),
            "dee",
            "selling pills",
            "someone",
            None,
        )
        .await
        .unwrap();
        let all = undo_all(&mut ann, run).await;
        assert_eq!(all.accounts, 1, "{all:?}");
        account(&state, "dee").await;
        assert_eq!(count(&state, &exists("eve")).await, 0);
        let bans_left = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_bans";
        assert_eq!(
            count(&state, bans_left).await,
            1,
            "the ban cascades with the account"
        );
    }

    #[tokio::test]
    async fn an_older_run_waits_for_the_newer_undo() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, run) = filing(&state).await;
        end(&mut ann, run).await;
        let run2 = begin(&mut ann, &secret).await;
        let r = op(&mut ann, AdminOp::ImportUndo { run }, None).await;
        assert!(refusal_of(&r).contains("later run"), "{r:?}");
        let r = op(&mut ann, AdminOp::ImportUndoPreview { run }, None).await;
        let AccountReply::Admin(AdminReply::ImportUndoPreview { counts, .. }) = r else {
            panic!("{r:?}")
        };
        assert_eq!(counts.later_runs, 1);
        undo_all(&mut ann, run2).await;
        // Its session's run went with it
        assert!(state.import.lock().await.is_none());
        let all = undo_all(&mut ann, run).await;
        assert_eq!(all.channels, 1);
        let r = op(&mut ann, AdminOp::ImportUndo { run: 999 }, None).await;
        assert!(refusal_of(&r).contains("No such run"), "{r:?}");
    }

    #[tokio::test]
    async fn a_run_someone_else_is_on_is_not_undone_under_them() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let (mut boss, _, secret) = admin_account(&state, "boss").await;
        let r = op(&mut boss, AdminOp::ImportUndo { run }, Some(code(&secret))).await;
        assert!(refusal_of(&r).contains("Another admin"), "{r:?}");
        // Theirs goes on
        assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
            .await
            .is_empty());
        // Gone, or done with it, it is free
        drop(ann);
        tokio::time::timeout(HANG, async {
            while state.sessions.len() > 1 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let r = op(&mut boss, AdminOp::ImportUndo { run }, Some(code(&secret))).await;
        let mut all = UndoneAll::default();
        assert!(undone(r, &mut all));
        assert_eq!(all.channels, 1);
    }

    #[tokio::test]
    async fn undo_of_a_delta_lowers_the_cursor_and_takes_that_runs_rows() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, run) = filing(&state).await;
        acked(
            &mut ann,
            run,
            601,
            None,
            100,
            text_rows(&[(100, 7, "first")]),
        )
        .await;
        end(&mut ann, run).await;

        let run2 = begin(&mut ann, &secret).await;
        assert!(channels(&mut ann, run2, vec![a_channel(602, "newer")])
            .await
            .is_empty());
        let rows = text_rows(&[(100, 7, "first, sent again"), (200, 7, "second")]);
        acked(&mut ann, run2, 601, None, 200, rows).await;
        acked(
            &mut ann,
            run2,
            602,
            None,
            300,
            text_rows(&[(300, 7, "in newer")]),
        )
        .await;
        end(&mut ann, run2).await;
        assert_eq!(cursors_after(&mut ann, 0).await.0, [(601, 200), (602, 300)]);

        let all = undo_all(&mut ann, run2).await;
        assert_eq!((all.channels, all.archive_rows), (1, 3), "{all:?}");
        // At once, whatever the worker has done
        assert_eq!(cursors_after(&mut ann, 0).await.0, [(601, 100)]);
        let gone = tidied(&state).await;
        assert_eq!(gone, 2, "its own row, and the new channel's");
        assert_eq!(rows_here(&state).await, 1);
        // It stays the first run's, as sent again
        let row = row_at(&state, 601, 0, 100).await.unwrap();
        assert_eq!(
            (row.body.as_str(), row.import_id),
            ("first, sent again", run)
        );
        assert!(
            live(&state, 601).await.is_some(),
            "and its channel is the first run's too"
        );

        // The next one undoes the first: a stored count, and all of it gone
        let all = undo_all(&mut ann, run).await;
        assert_eq!(all.channels, 1);
        assert_eq!(tidied(&state).await, 1);
        assert_eq!(rows_here(&state).await, 0);
    }

    /// Undo, and go again at once without the tick: the channel would be back under the
    /// same key with the old rows in it, and they would stay. So the new run waits.
    #[tokio::test]
    async fn a_rerun_waits_for_the_undo_and_old_private_rows_are_gone() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
        let private = || ImportChannel {
            see: ImportGate::Roles(vec![11]),
            ..a_channel(602, "staff")
        };
        assert!(channels(&mut ann, run, vec![private()]).await.is_empty());
        acked(
            &mut ann,
            run,
            602,
            None,
            100,
            text_rows(&[(100, 7, "ticked, then not")]),
        )
        .await;
        end(&mut ann, run).await;
        undo_all(&mut ann, run).await;
        assert_eq!(rows_here(&state).await, 1);

        let r = op(&mut ann, begin_op(GUILD), None).await;
        assert_eq!(refusal_of(&r), "Still clearing the last undo.");
        assert_eq!(tidied(&state).await, 1);
        let options = ImportOptions {
            messages: false,
            acknowledged: false,
            ..all_on()
        };
        let run2 = begin_under(&mut ann, options).await;
        roles(&mut ann, run2, vec![role(11, "Crew", 0)]).await;
        assert!(channels(&mut ann, run2, vec![private()]).await.is_empty());
        assert_eq!(rows_here(&state).await, 0);
    }

    /// Empty or not, its mark is written, or a new run would wait for ever.
    #[tokio::test]
    async fn an_undo_with_no_rows_still_clears() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        end(&mut ann, run).await;
        undo_all(&mut ann, run).await;
        assert_eq!(rows_here(&state).await, 0);
        tidied(&state).await;
        let r = op(&mut ann, begin_op(GUILD), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::ImportBackingUp { .. })),
            "{r:?}"
        );
    }

    #[tokio::test]
    async fn the_undo_preview_reads_a_count_and_not_every_row() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let mut m = moved(&state, &subject).await;
        let q = "INSERT INTO voipc_log (conv, seq, sender, epoch, server_at, keep_until, ct)
                 SELECT 'c:dc-601', 1, id, 1, 1, 9999999999999, x'00' FROM acct_users LIMIT 1";
        sql(&state, q).await;
        // Someone's own deletion since: the stored count reads a little high
        sql(&state, "DELETE FROM voipc_archive WHERE dc_id = 100").await;
        let r = op(&mut m.ann, AdminOp::ImportUndoPreview { run: m.run }, None).await;
        let AccountReply::Admin(AdminReply::ImportUndoPreview { counts, run }) = r else {
            panic!("{r:?}")
        };
        assert_eq!(run, m.run);
        assert_eq!(
            counts,
            ImportUndoCounts {
                channels: 2,
                live_posts: 1,
                groups: 2,
                placeholders: 2,
                claimed_kept: 1,
                archive_rows: 3,
                emotes: 1,
                later_runs: 0,
            }
        );
        let r = op(&mut m.ann, AdminOp::ImportUndoPreview { run: 999 }, None).await;
        assert!(refusal_of(&r).contains("No such run"), "{r:?}");
    }

    /// Someone's word outlives what it was about.
    #[tokio::test]
    async fn a_hide_outlives_an_undo_and_a_new_import() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, run) = filing(&state).await;
        let rows = text_rows(&[(100, 7, "bea's"), (101, 7, "she deleted this")]);
        acked(&mut ann, run, 601, None, 101, rows).await;
        end(&mut ann, run).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 7, id).await;
        mine_done(&mut bea, ArchiveAction::Hide, one_row(id, 100)).await;
        mine_done(&mut bea, ArchiveAction::Delete, one_row(id, 101)).await;

        undo_all(&mut ann, run).await;
        tidied(&state).await;
        assert_eq!(rows_here(&state).await, 0);
        let run2 = begin(&mut ann, &secret).await;
        assert!(channels(&mut ann, run2, vec![a_channel(601, "lounge")])
            .await
            .is_empty());
        let rows = text_rows(&[(100, 7, "bea's"), (101, 7, "she deleted this")]);
        assert_eq!(acked(&mut ann, run2, 601, None, 101, rows).await, (1, 1));

        let id = lounge(&state).await;
        enter(&mut bea, id).await;
        let mut cal = standing(&state, "cal", 500, id).await;
        assert!(reads(&mut cal, id).await.is_empty());
        let (rows, _) = page(&mut bea, id, "").await;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].hidden, "{rows:?}");
    }

    fn with_emotes(state: &mut Arc<ServerState>, names: &[&str]) -> std::path::PathBuf {
        use sha2::{Digest, Sha256};
        let dir = std::env::temp_dir().join(format!(
            "voipc-emotes-undo-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let png = b"\x89PNG\r\n\x1a\nthe relay never decodes this";
        let hash = hex::encode(Sha256::digest(png));
        std::fs::write(dir.join(&hash), png).unwrap();
        let emotes: Vec<_> = names
            .iter()
            .map(|n| serde_json::json!({"name": n, "hash": hash, "sticker": false, "w": 64, "h": 64}))
            .collect();
        let manifest = serde_json::json!({"stickers": false, "emotes": emotes});
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        let cfg = crate::config::EmotesConfig {
            dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        Arc::get_mut(state).unwrap().emotes =
            Some(Arc::new(crate::emotes::EmoteStore::open(&cfg).unwrap()));
        dir
    }

    fn emote_names(state: &ServerState) -> Vec<String> {
        let ServerMessage::EmoteList { emotes, .. } = state.emotes.as_ref().unwrap().list() else {
            unreachable!()
        };
        let mut names: Vec<String> = emotes.into_iter().map(|e| e.name).collect();
        names.sort();
        names
    }

    /// An undo goes by the ledger's names, so those follow what is done by hand.
    #[tokio::test]
    async fn an_undo_takes_its_emotes_and_not_one_added_by_hand_under_that_name() {
        let (mut state, _db, _) = relay(RegistrationMode::Open).await;
        let dir = with_emotes(&mut state, &["wave", "hey", "keep", "plain"]);
        let (mut ann, _, run) = running(&state).await;
        for (dc_id, name) in [(701, "wave"), (702, "hey"), (703, "plain"), (704, "never")] {
            let step = AdminOp::ImportEmote {
                run,
                dc_id,
                name: name.into(),
            };
            op(&mut ann, step, None).await;
        }
        end(&mut ann, run).await;

        let keep_hash = {
            let ServerMessage::EmoteList { emotes, .. } = state.emotes.as_ref().unwrap().list()
            else {
                unreachable!()
            };
            emotes[0].clone()
        };
        ann.send(&ClientMessage::EmoteRemove {
            names: strings(&["wave"]),
        })
        .await;
        heard(&mut ann).await;
        ann.send(&ClientMessage::EmoteAdd {
            emote: Emote {
                name: "wave".into(),
                ..keep_hash
            },
        })
        .await;
        heard(&mut ann).await;
        ann.send(&ClientMessage::EmoteRename {
            from: "hey".into(),
            to: "hello".into(),
        })
        .await;
        heard(&mut ann).await;
        assert_eq!(emote_names(&state), ["hello", "keep", "plain", "wave"]);

        let all = undo_all(&mut ann, run).await;
        assert_eq!(all.emotes, 2, "{all:?}");
        assert_eq!(emote_names(&state), ["keep", "wave"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    // ── The dashboard ──

    async fn listed(c: &mut Client, search: &str, filter: MoveFilter) -> (u32, Vec<MoveAccount>) {
        let step = AdminOp::MoveAccounts {
            search: search.into(),
            offset: 0,
            filter,
        };
        match op(c, step, None).await {
            AccountReply::Admin(AdminReply::MoveAccounts {
                total,
                rows,
                filter: said,
                ..
            }) => {
                assert_eq!(said, filter);
                (total, rows)
            }
            other => panic!("{other:?}"),
        }
    }

    fn names_in(rows: &[MoveAccount]) -> Vec<String> {
        let mut names: Vec<String> = rows.iter().map(|r| r.user.name.clone()).collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn move_accounts_filters_and_blanks_for_a_reader_without_star() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let mut m = moved(&state, &subject).await;
        let (mut reader, _, _) = holder(&state, "reader", &["users:read"]).await;
        let (mut nobody, _) = register(&state, "nobody").await;

        let (total, rows) = listed(&mut m.ann, "", MoveFilter::All).await;
        assert_eq!(total as usize, rows.len());
        assert_eq!(
            names_in(&rows),
            ["ann", "dc-1003", "dee", "eve", "nobody", "reader"]
        );
        let of = |name: &str| rows.iter().find(|r| r.user.name == name).unwrap();
        assert_eq!(of("ann").state, MoveState::NotImported);
        assert_eq!(of("ann").dc_id, "");
        assert!(of("ann").user.totp, "the same as the list of users says");
        assert!(!of("eve").user.totp);
        assert_eq!(
            (of("dee").state, of("dee").dc_id.as_str()),
            (MoveState::Claimed, "1001")
        );
        assert_eq!(
            (of("eve").state, of("eve").dc_id.as_str()),
            (MoveState::Waiting, "1002")
        );
        assert_eq!(
            (of("dc-1003").state, of("dc-1003").dc_id.as_str()),
            (MoveState::Banned, "1003")
        );
        // Only a row nobody opened goes, and it says when
        let soon = l4f_accounts::util::now() + 90 * DAY;
        assert!(
            (soon - of("eve").expires_at).abs() < 60,
            "{}",
            of("eve").expires_at
        );
        assert_eq!((of("dee").expires_at, of("dc-1003").expires_at), (0, 0));

        for (filter, want) in [
            (MoveFilter::Waiting, vec!["eve"]),
            (MoveFilter::Claimed, vec!["dee"]),
            (MoveFilter::Banned, vec!["dc-1003"]),
        ] {
            let (total, rows) = listed(&mut m.ann, "", filter).await;
            assert_eq!(
                (total as usize, names_in(&rows)),
                (want.len(), strings(&want)),
                "{filter:?}"
            );
        }

        // A Discord id is `*`'s, and so is who was banned there: someone who may read the
        // list sees the rest
        let (_, rows) = listed(&mut reader, "", MoveFilter::All).await;
        assert_eq!(rows.len(), 5);
        assert!(rows.iter().all(|r| r.dc_id.is_empty()), "{rows:?}");
        assert_eq!(
            rows.iter().find(|r| r.user.name == "dee").unwrap().state,
            MoveState::Claimed
        );
        // Someone who may not does not
        let step = AdminOp::MoveAccounts {
            search: String::new(),
            offset: 0,
            filter: MoveFilter::All,
        };
        let r = op(&mut nobody, step, None).await;
        assert!(refusal_of(&r).contains("may not"), "{r:?}");

        // What is typed is plain text, and looks only at the name
        let (total, rows) = listed(&mut m.ann, "EV", MoveFilter::All).await;
        assert_eq!((total, names_in(&rows)), (1, strings(&["eve"])));
        assert_eq!(listed(&mut m.ann, "%", MoveFilter::All).await.0, 0);
        assert_eq!(listed(&mut m.ann, "d_e", MoveFilter::All).await.0, 0);
        assert_eq!(listed(&mut m.ann, "d!", MoveFilter::All).await.0, 0);
        // And it comes a page at a time, the total apart
        let step = AdminOp::MoveAccounts {
            search: String::new(),
            offset: 5,
            filter: MoveFilter::All,
        };
        let r = op(&mut m.ann, step, None).await;
        let AccountReply::Admin(AdminReply::MoveAccounts { total, rows, .. }) = r else {
            panic!("{r:?}")
        };
        assert_eq!((total, rows.len()), (6, 1));
    }

    /// Who was banned on Discord is `*`'s, on every list, and it goes by the mark: someone
    /// who chose such a name is listed, and a banned row that kept a real one is not.
    #[tokio::test]
    async fn the_discord_banned_are_stars_alone() {
        async fn users(c: &mut Client, search: &str) -> (u32, Vec<String>) {
            let step = AdminOp::Users {
                search: search.into(),
                offset: 0,
            };
            match op(c, step, None).await {
                AccountReply::Admin(AdminReply::Users { total, users, .. }) => {
                    (total, users.into_iter().map(|u| u.name).collect())
                }
                other => panic!("{other:?}"),
            }
        }
        async fn holding(c: &mut Client, group: &str) -> (u32, Vec<String>) {
            let step = AdminOp::GroupMembers {
                name: group.into(),
                offset: 0,
            };
            match op(c, step, None).await {
                AccountReply::Admin(AdminReply::Members { total, users, .. }) => {
                    (total, users.into_iter().map(|u| u.name).collect())
                }
                other => panic!("{other:?}"),
            }
        }
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let mut m = moved(&state, &subject).await;
        let (mut reader, _, _) = holder(&state, "reader", &["users:read"]).await;
        let (mut nobody, _) = register(&state, "nobody").await;
        chose_before(&state, "dc-9").await;
        let banned = account(&state, "dc-1003").await.id;
        let found = |id: AccountId| AdminOp::User { id: id.0 };
        let anyone = AccountId([9; 16]);
        let name = "dc-1003".to_string();

        let (total, rows) = listed(&mut reader, "", MoveFilter::All).await;
        assert_eq!(total as usize, rows.len());
        assert!(!names_in(&rows).contains(&name), "{rows:?}");
        assert_eq!(listed(&mut reader, "dc-1", MoveFilter::All).await.0, 0);
        let (_, rows) = listed(&mut reader, "dc-", MoveFilter::All).await;
        assert_eq!(names_in(&rows), ["dc-9"], "who chose it stays listed");
        let step = AdminOp::MoveAccounts {
            search: String::new(),
            offset: 0,
            filter: MoveFilter::Banned,
        };
        let r = op(&mut reader, step.clone(), None).await;
        assert!(refusal_of(&r).contains("Only an admin"), "{r:?}");

        let (total, names) = users(&mut reader, "").await;
        assert_eq!(total as usize, names.len());
        assert!(!names.contains(&name), "{names:?}");
        assert_eq!(users(&mut reader, "dc-").await.1, ["dc-9"]);
        assert_eq!(users(&mut reader, "dc-1").await.0, 0);

        let (total, names) = holding(&mut reader, "user").await;
        assert_eq!(total as usize, names.len());
        assert!(!names.contains(&name), "{names:?}");
        assert!(names.contains(&"dc-9".to_string()), "{names:?}");

        let hidden = op(&mut reader, found(banned), None).await;
        let random = op(&mut reader, found(anyone), None).await;
        assert_eq!(refusal_of(&hidden), refusal_of(&random));

        // Someone who may read nothing cannot tell the banned from anyone: no new oracle
        let hidden = op(&mut nobody, found(banned), None).await;
        let random = op(&mut nobody, found(anyone), None).await;
        assert_eq!(refusal_of(&hidden), refusal_of(&random));

        // `*` sees it on all four
        let (_, rows) = listed(&mut m.ann, "", MoveFilter::All).await;
        assert!(names_in(&rows).contains(&name), "{rows:?}");
        let r = op(&mut m.ann, step, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::MoveAccounts { .. })),
            "{r:?}"
        );
        assert!(users(&mut m.ann, "").await.1.contains(&name));
        assert!(holding(&mut m.ann, "user").await.1.contains(&name));
        let r = op(&mut m.ann, found(banned), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::User { .. })),
            "{r:?}"
        );

        // By the mark: this row kept a name of its own
        sql(
            &state,
            "UPDATE acct_users SET username = 'kept-name' WHERE username = 'dc-1003'",
        )
        .await;
        assert_eq!(listed(&mut reader, "kept", MoveFilter::All).await.0, 0);
        assert_eq!(users(&mut reader, "kept").await.0, 0);
        assert_eq!(listed(&mut m.ann, "kept", MoveFilter::All).await.0, 1);
    }

    #[tokio::test]
    async fn fifty_accounts_a_page() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let rows = (0..60)
            .map(|i| member(5000 + i, &format!("m{i}"), &[]))
            .collect();
        members(&mut ann, run, rows).await;
        let (total, rows) = listed(&mut ann, "", MoveFilter::Waiting).await;
        assert_eq!((total, rows.len()), (60, 50));
    }

    #[tokio::test]
    async fn the_status_counts() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let mut m = moved(&state, &subject).await;
        left_out(&mut m.ann, "1050", true, false).await;
        let r = op(&mut m.ann, AdminOp::MoveStatus, None).await;
        let AccountReply::Admin(AdminReply::MoveStatus {
            claimed,
            waiting,
            banned,
            power_waiting,
            excluded,
            unclaimed_days,
            runs,
        }) = r
        else {
            panic!("{r:?}")
        };
        assert_eq!(
            (
                claimed,
                waiting,
                banned,
                power_waiting,
                excluded,
                unclaimed_days
            ),
            (1, 1, 1, 1, 1, 90)
        );
        assert_eq!(runs.len(), 1);
        let run = &runs[0];
        assert_eq!(
            (run.id, run.guild_id.as_str(), run.by.as_str()),
            (m.run, GUILD, "ann")
        );
        assert_eq!((run.accounts, run.groups, run.clearing), (2, 2, false));
        assert!(run.finished_at.is_some() && run.undone_at.is_none());

        // It says while an undo is still clearing, which is why a new run waits: left
        // halfway, with the worker's part done, and then the other way round
        let of = |r: AccountReply| match r {
            AccountReply::Admin(AdminReply::MoveStatus { runs, .. }) => runs,
            other => panic!("{other:?}"),
        };
        let first = op(&mut m.ann, AdminOp::ImportUndo { run: m.run }, None).await;
        assert!(undone(first, &mut UndoneAll::default()), "there is more");
        tidied(&state).await;
        let runs = of(op(&mut m.ann, AdminOp::MoveStatus, None).await);
        assert!(runs[0].undone_at.is_some() && runs[0].clearing, "{runs:?}");
        let q = format!(
            "UPDATE voipc_imports SET archive_done_at = NULL WHERE id = {}",
            m.run
        );
        sql(&state, &q).await;
        undo_all(&mut m.ann, m.run).await;
        let runs = of(op(&mut m.ann, AdminOp::MoveStatus, None).await);
        assert!(runs[0].clearing, "{runs:?}");
        tidied(&state).await;
        let runs = of(op(&mut m.ann, AdminOp::MoveStatus, None).await);
        assert!(runs[0].undone_at.is_some() && !runs[0].clearing, "{runs:?}");

        // An empty relay says nothing, and says it in numbers
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, _) = admin_account(&state, "ann").await;
        let r = op(&mut ann, AdminOp::MoveStatus, None).await;
        assert!(
            matches!(
                r,
                AccountReply::Admin(AdminReply::MoveStatus {
                    claimed: 0,
                    waiting: 0,
                    banned: 0,
                    ..
                })
            ),
            "{r:?}"
        );
    }

    /// A person's export says what the move holds on them, and is silent on someone it holds
    /// nothing on. The id is a string: a JS number cannot hold one.
    #[tokio::test]
    async fn an_accounts_export_says_what_the_move_holds_on_them() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, info, secret) = admin_account(&state, "ann").await;
        let run = begin(&mut ann, &secret).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let export = |id| {
            let relay = state.accounts.clone().unwrap();
            async move { relay.accounts.export(id).await.unwrap() }
        };
        let dee = account(&state, "dee").await.id;
        let said = export(dee).await;
        let held = &said["app"]["discord_member"];
        assert_eq!(held["dc_id"], "1001", "{said}");
        assert_eq!(held["joined_at"], 1_400_000_000);
        assert!(held["imported_at"].as_i64().unwrap() > 0, "{said}");
        assert!(held["claimed_at"].is_null(), "{said}");
        // Who opened it, and when
        come(&state, &subject, 1001, &["dee"]).await.unwrap();
        let said = export(dee).await;
        assert!(
            said["app"]["discord_member"]["claimed_at"]
                .as_i64()
                .unwrap()
                > 0,
            "{said}"
        );
        // The control: an account the move has nothing on
        let said = export(AccountId(info.id)).await;
        assert!(said["app"].get("identity_key").is_some(), "{said}");
        assert!(said["app"].get("discord_member").is_none(), "{said}");
    }

    // ── A whole run: the real driver, a stand-in Discord, a real relay ──

    // ── What the review of the move found ──

    const PRIVATE_NOW: &str =
        "Private on Discord now and open here. Give it a gate, then run again.";

    /// No new state: `archive_private` only goes one way, so a brief closure on Discord
    /// would block the channel for good.
    #[tokio::test]
    async fn a_channel_closed_on_discord_since_is_named_while_it_is_open_here() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
        for see in [ImportGate::Closed, ImportGate::Roles(vec![11])] {
            let row = ImportChannel {
                see,
                ..a_channel(601, "lounge")
            };
            let named = channels(&mut ann, run, vec![row]).await;
            assert_eq!(named, [(601, PRIVATE_NOW.to_string())]);
        }
        assert!(!is_private(&state, 601).await, "nothing was stored");
        assert!(gate_of(&state, 601).await.groups.is_empty());
        // Open on Discord again: the control, and it goes on as if nothing happened
        let open = a_channel(601, "lounge");
        assert!(channels(&mut ann, run, vec![open]).await.is_empty());

        // A gate set by hand is what the words ask for, and it stays that gate
        let (id, ..) = live(&state, 601).await.unwrap();
        let gate = ChannelGate {
            groups: strings(&["crew"]),
            speakers: vec![],
        };
        let step = AdminOp::GateSet {
            channel_id: id,
            gate,
        };
        let r = op(&mut ann, step, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );
        let closed = ImportChannel {
            see: ImportGate::Closed,
            ..a_channel(601, "lounge")
        };
        assert!(channels(&mut ann, run, vec![closed]).await.is_empty());
        assert_eq!(gate_of(&state, 601).await.groups, ["crew"]);
    }

    /// The gate those words asked for is what keeps its new rows from everyone: past `*`
    /// it may only narrow from then on. Open there too, nothing changes.
    #[tokio::test]
    async fn a_channel_closed_since_and_gated_by_hand_is_private_from_then_on() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        roles(
            &mut ann,
            run,
            vec![role(11, "Crew", 0), role(12, "Core", 0)],
        )
        .await;
        assert!(channels(&mut ann, run, vec![a_channel(602, "open")])
            .await
            .is_empty());
        let gate_set = |channel_id, groups: &[&str]| AdminOp::GateSet {
            channel_id,
            gate: ChannelGate {
                groups: strings(groups),
                speakers: vec![],
            },
        };
        let (closed_there, ..) = live(&state, 601).await.unwrap();
        let (open_there, ..) = live(&state, 602).await.unwrap();
        for id in [closed_there, open_there] {
            let r = op(&mut ann, gate_set(id, &["core", "crew"]), None).await;
            assert!(
                matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
                "{r:?}"
            );
        }
        let rows = vec![
            ImportChannel {
                see: ImportGate::Closed,
                ..a_channel(601, "lounge")
            },
            a_channel(602, "open"),
        ];
        assert!(channels(&mut ann, run, rows).await.is_empty());
        assert!(is_private(&state, 601).await);
        assert!(!is_private(&state, 602).await);

        let (mut chan, info, _) = holder(&state, "chan", &["voipc:channels"]).await;
        give(&state, info.id, "crew", true).await;
        for groups in [&[][..], &["user"][..], &["core", "crew", "user"][..]] {
            let r = op(&mut chan, gate_set(closed_there, groups), None).await;
            assert!(
                refusal_of(&r).contains("only an admin"),
                "{groups:?}: {r:?}"
            );
        }
        assert_eq!(gate_of(&state, 601).await.groups, ["core", "crew"]);
        let r = op(&mut chan, gate_set(closed_there, &["crew"]), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );
        // The control: the same gate on a channel Discord still has open
        let r = op(&mut chan, gate_set(open_there, &[]), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );
    }

    /// Every account holds `user`, so a gate of it keeps nobody with an account out.
    #[tokio::test]
    async fn a_gate_of_user_counts_as_open_for_what_was_private() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
        let gate_set = |channel_id, groups: &[&str]| AdminOp::GateSet {
            channel_id,
            gate: ChannelGate {
                groups: strings(groups),
                speakers: vec![],
            },
        };
        let (lounge, ..) = live(&state, 601).await.unwrap();
        let r = op(&mut ann, gate_set(lounge, &["user"]), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );
        let closed = |dc_id, name| ImportChannel {
            see: ImportGate::Closed,
            ..a_channel(dc_id, name)
        };
        let named = channels(&mut ann, run, vec![closed(601, "lounge")]).await;
        assert_eq!(named, [(601, PRIVATE_NOW.to_string())]);
        assert!(!is_private(&state, 601).await, "nothing was stored");

        // One already flagged takes no rows behind it
        assert!(channels(&mut ann, run, vec![closed(602, "staff")])
            .await
            .is_empty());
        assert!(is_private(&state, 602).await);
        let (staff, ..) = live(&state, 602).await.unwrap();
        let r = op(&mut ann, gate_set(staff, &["user"]), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );
        let filable = crate::accounts::archive::may_file(&state, relay_of(&state), 602)
            .await
            .unwrap();
        assert!(filable.is_err(), "{filable:?}");

        // The control: a gate that keeps someone out passes both
        for id in [lounge, staff] {
            let r = op(&mut ann, gate_set(id, &["crew"]), None).await;
            assert!(
                matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
                "{r:?}"
            );
        }
        assert!(channels(&mut ann, run, vec![closed(601, "lounge")])
            .await
            .is_empty());
        assert!(is_private(&state, 601).await);
        let filable = crate::accounts::archive::may_file(&state, relay_of(&state), 602)
            .await
            .unwrap();
        assert!(filable.is_ok(), "{filable:?}");
    }

    async fn unlink(state: &ServerState, name: &str, dc_id: u64) {
        let who = account(state, name).await;
        assert!(relay_of(state)
            .store()
            .delete_credential(
                who.id,
                &Kind::Discord.credential_kind(),
                dc_id.to_string().as_bytes()
            )
            .await
            .unwrap());
    }

    async fn linked_to(state: &ServerState, dc_id: u64) -> Option<AccountId> {
        relay_of(state)
            .store()
            .credential(
                &Kind::Discord.credential_kind(),
                dc_id.to_string().as_bytes(),
            )
            .await
            .unwrap()
            .map(|c| c.user_id)
    }

    async fn marked(state: &ServerState, dc_id: u64) -> bool {
        let q = format!(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders WHERE dc_id = {dc_id}"
        );
        count(state, &q).await == 1
    }

    /// An undo forgets a run, and not that someone took their Discord off on purpose.
    #[tokio::test]
    async fn an_undo_does_not_link_discord_back_to_someone_who_took_it_off() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (_w, _, _) = register_with(&state, "wendy").await;
        let wendy = account(&state, "wendy").await;
        link_directly(&state, wendy.id, "1003").await;
        let (mut ann, secret, run) = running(&state).await;
        let rows = vec![
            member(1001, "dee", &[]),
            member(1002, "eve", &[]),
            member(1003, "wendy", &[]),
        ];
        members(&mut ann, run, rows).await;
        let (_dee, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        let (_eve, _) = come(&state, &subject, 1002, &["eve"]).await.unwrap();
        unlink(&state, "dee", 1001).await;
        unlink(&state, "wendy", 1003).await;
        end(&mut ann, run).await;

        let all = undo_all(&mut ann, run).await;
        assert_eq!(all.kept_claimed, 3, "they all count");
        for dc_id in [1001, 1002, 1003] {
            assert!(marked(&state, dc_id).await, "{dc_id}");
        }
        tidied(&state).await;

        let run = begin(&mut ann, &secret).await;
        let accounts = "SELECT CAST(COUNT(*) AS BIGINT) FROM acct_users";
        let before = count(&state, accounts).await;
        let dee_now = ImportMember {
            shown_as: "Her Discord Nick".into(),
            ..member(1001, "dee", &[])
        };
        let done = members(
            &mut ann,
            run,
            vec![
                dee_now,
                member(1002, "eve", &[]),
                member(1003, "wendy", &[]),
            ],
        )
        .await;
        assert_eq!((done.unlinked, done.made), (2, 0), "{done:?}");
        assert_eq!(count(&state, accounts).await, before, "no second account");
        assert!(linked_to(&state, 1001).await.is_none());
        assert!(linked_to(&state, 1003).await.is_none());
        let dee = account(&state, "dee").await;
        let shown = relay_of(&state).profiles(&[dee.id.0]).await.unwrap();
        assert_ne!(shown[0].name.as_deref(), Some("Her Discord Nick"));
        assert!(marked(&state, 1002).await, "eve is found by her credential");

        // And on a ban: someone who opened an account is named and left alone
        let (made, converted, claimed) = bans(&mut ann, run, &[1001]).await;
        assert_eq!((made, converted), (0, 0));
        assert_eq!(claimed, ["dee"]);
        let dee = account(&state, "dee").await;
        assert_eq!(dee.status, l4f_accounts::model::UserStatus::Active);
        assert!(linked_to(&state, 1001).await.is_none());
    }

    /// The other order: still linked at the undo, and it comes off before the next run.
    #[tokio::test]
    async fn taking_discord_off_after_an_undo_does_not_link_it_back_either() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        come(&state, &subject, 1001, &["dee"]).await.unwrap();
        end(&mut ann, run).await;
        let all = undo_all(&mut ann, run).await;
        assert_eq!(all.kept_claimed, 1);
        tidied(&state).await;
        unlink(&state, "dee", 1001).await;

        let run = begin(&mut ann, &secret).await;
        let dee_now = ImportMember {
            shown_as: "Her Discord Nick".into(),
            ..member(1001, "dee", &[])
        };
        let done = members(&mut ann, run, vec![dee_now]).await;
        assert_eq!((done.unlinked, done.made), (1, 0), "{done:?}");
        let dee = account(&state, "dee").await;
        let shown = relay_of(&state).profiles(&[dee.id.0]).await.unwrap();
        assert_ne!(shown[0].name.as_deref(), Some("Her Discord Nick"));
        let (made, converted, claimed) = bans(&mut ann, run, &[1001]).await;
        assert_eq!((made, converted), (0, 0));
        assert_eq!(claimed, ["dee"]);
        let dee = account(&state, "dee").await;
        assert_eq!(dee.status, l4f_accounts::model::UserStatus::Active);
        assert!(linked_to(&state, 1001).await.is_none());

        // And a ban's removal still knows which rows were hers
        assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
            .await
            .is_empty());
        let recent = at_ms(now_ms() - 600_000);
        let rows = vec![
            a_row(recent, 1001, "hers"),
            a_row(recent + 1, 9, "another's"),
        ];
        acked(&mut ann, run, 601, None, recent + 1, rows).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 500, id).await;
        crate::bans::add(
            &state,
            crate::bans::Target::Account(dee.id.0),
            "dee",
            "selling pills",
            "someone",
            None,
        )
        .await
        .unwrap();
        let step = AdminOp::RemovePosts {
            name: "dee".into(),
            window_secs: 3600,
        };
        let r = op(&mut ann, step, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PostsRemoved { .. })),
            "{r:?}"
        );
        assert_eq!(reads(&mut bea, id).await, ["another's"]);
    }

    /// However its mark went, an account someone opened is not one a run left behind:
    /// `a_run_that_died_between_writes_heals` is the control, with no identity.
    #[tokio::test]
    async fn an_opened_account_with_no_mark_is_not_adopted() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        come(&state, &subject, 1001, &["dee"]).await.unwrap();
        unlink(&state, "dee", 1001).await;
        sql(&state, "DELETE FROM voipc_placeholders").await;

        let dee_now = ImportMember {
            shown_as: "Her Discord Nick".into(),
            ..member(1001, "dee", &[])
        };
        let done = members(&mut ann, run, vec![dee_now]).await;
        assert_eq!(
            (done.unlinked, done.made, done.updated),
            (1, 0, 0),
            "{done:?}"
        );
        assert!(done.failed.is_empty(), "{done:?}");
        let dee = account(&state, "dee").await;
        let shown = relay_of(&state).profiles(&[dee.id.0]).await.unwrap();
        assert_ne!(shown[0].name.as_deref(), Some("Her Discord Nick"));
        assert!(linked_to(&state, 1001).await.is_none());
        assert!(!marked(&state, 1001).await, "nothing written");

        let (made, converted, claimed) = bans(&mut ann, run, &[1001]).await;
        assert_eq!((made, converted), (0, 0));
        assert_eq!(claimed, ["dee"]);
        let dee = account(&state, "dee").await;
        assert_eq!(dee.status, l4f_accounts::model::UserStatus::Active);
        assert!(linked_to(&state, 1001).await.is_none());
        assert!(!marked(&state, 1001).await, "nothing written");
    }

    fn owned(id: u64, parent: u64, owner: u64, name: &str, replies: u32) -> ImportThread {
        ImportThread {
            owner: Some(owner),
            ..a_thread(id, parent, name, replies)
        }
    }

    /// What every reader gets of a thread's opening row someone took back.
    fn neutral(id: u64, replies: u32) -> ArchiveRow {
        ArchiveRow {
            id: id.to_string(),
            author: String::new(),
            author_id: String::new(),
            at_ms: discord::snowflake_ms(id as i64).max(0) as u64,
            body: String::new(),
            thread: String::new(),
            reply_to: String::new(),
            reactions: vec![],
            pinned: false,
            thread_name: "Thread".into(),
            replies,
            mine: false,
            hidden: false,
        }
    }

    #[tokio::test]
    async fn who_named_a_thread_is_its_author_while_it_has_no_other() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = vec![owned(90, 601, 7, "lone", 1)];
        assert_eq!(threads(&mut ann, run, rows).await, (1, 0));
        assert_eq!(row_at(&state, 601, 0, 90).await.unwrap().author, Some(7));
        // Its message says who wrote it, whichever comes first
        let rows = vec![a_row(90, 8, "starts it")];
        acked(&mut ann, run, 601, None, 90, rows).await;
        assert_eq!(row_at(&state, 601, 0, 90).await.unwrap().author, Some(8));
        let rows = vec![a_row(91, 8, "starts another")];
        acked(&mut ann, run, 601, None, 91, rows).await;
        let rows = vec![owned(91, 601, 7, "another", 1)];
        threads(&mut ann, run, rows).await;
        assert_eq!(row_at(&state, 601, 0, 91).await.unwrap().author, Some(8));
        // Discord not saying, or anonymised on the importer
        threads(&mut ann, run, vec![a_thread(92, 601, "nobody's", 0)]).await;
        assert_eq!(row_at(&state, 601, 0, 92).await.unwrap().author, None);
        // Key 0 is whoever wrote it: no id of 0 gets near a table
        let r = op(
            &mut ann,
            AdminOp::ImportThreads {
                run,
                rows: vec![owned(93, 601, 0, "zero", 0)],
            },
            None,
        )
        .await;
        assert!(frame_refusal(&r).contains("cannot be right"), "{r:?}");
    }

    /// Dan's wish reaches his thread's name, on every delta, and only his.
    #[tokio::test]
    async fn a_thread_name_someone_took_back_does_not_come_back() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        wish(&state, 7, 0, i64::MAX, true).await;
        let rows = vec![
            owned(90, 601, 7, "My diagnosis", 3),
            owned(91, 601, 8, "Movie night", 1),
        ];
        assert_eq!(threads(&mut ann, run, rows).await, (1, 1));
        let row = row_at(&state, 601, 0, 90).await.unwrap();
        assert_eq!(row.thread_name.as_deref(), Some("Thread"));
        assert_eq!((row.author, row.name.as_str(), row.replies), (None, "", 3));
        let control = row_at(&state, 601, 0, 91).await.unwrap();
        assert_eq!(control.thread_name.as_deref(), Some("Movie night"));
        assert_eq!(control.author, Some(8));
        // A span of the thread's own id, on another thread: only what it covers
        wish(&state, 8, 91, 91, true).await;
        let rows = vec![owned(92, 601, 8, "Still here", 1)];
        assert_eq!(threads(&mut ann, run, rows).await, (1, 0));
    }

    /// A wish made after the last run has no delta to wait for: the row knows its owner.
    #[tokio::test]
    async fn a_wish_after_the_last_run_reaches_a_thread_with_no_first_message() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = vec![owned(90, 601, 7, "My diagnosis", 3)];
        threads(&mut ann, run, rows).await;
        let id = lounge(&state).await;
        let mut dan = standing(&state, "dan", 7, id).await;
        let mut bea = standing(&state, "bea", 9, id).await;
        assert!(page(&mut dan, id, "").await.0[0].mine, "his to take back");
        assert_eq!(
            mine_done(&mut dan, ArchiveAction::Delete, ArchiveScope::Everything).await,
            1
        );
        // Before the worker, for everybody
        for c in [&mut dan, &mut bea] {
            assert_eq!(page(c, id, "").await.0, [neutral(90, 3)]);
        }
        assert_eq!(tidied(&state).await, 0, "no row went");
        let row = row_at(&state, 601, 0, 90).await.unwrap();
        assert_eq!(row.thread_name.as_deref(), Some("Thread"));
        assert_eq!((row.author, row.replies), (None, 3));
        // And a delta names it once more, for nothing but its count
        let rows = vec![owned(90, 601, 7, "My diagnosis", 5)];
        assert_eq!(threads(&mut ann, run, rows).await, (0, 1));
        let row = row_at(&state, 601, 0, 90).await.unwrap();
        assert_eq!(row.thread_name.as_deref(), Some("Thread"));
        assert_eq!((row.author, row.replies), (None, 5));
        assert_eq!(page(&mut bea, id, "").await.0, [neutral(90, 5)]);
    }

    /// The thread's replies are other people's: a way in stays, and none of Dan's words.
    #[tokio::test]
    async fn taking_back_a_threads_first_post_leaves_a_way_in_and_none_of_its_words() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let first = ImportMessage {
            pinned: true,
            reply_to: Some(50),
            reactions: vec![ImportReaction {
                emoji: ":wave:".into(),
                count: 3,
            }],
            ..a_row(100, 7, "the first post")
        };
        acked(&mut ann, run, 601, None, 100, vec![first]).await;
        threads(&mut ann, run, vec![a_thread(100, 601, "Secret title", 1)]).await;
        let reply = vec![a_row(101, 8, "a reply"), a_row(102, 7, "dan again")];
        acked(&mut ann, run, 601, Some(100), 102, reply).await;
        let plain = vec![a_row(103, 7, "a plain one")];
        acked(&mut ann, run, 601, None, 103, plain).await;
        let id = lounge(&state).await;
        let mut dan = standing(&state, "dan", 7, id).await;
        let mut bea = standing(&state, "bea", 9, id).await;
        enter(&mut ann, id).await;
        let in_thread = |pinned: bool, thread: &str| AccountRequest::ArchiveFetch {
            channel_id: id,
            thread: thread.into(),
            before: String::new(),
            pinned,
        };

        mine_done(&mut dan, ArchiveAction::Hide, one_row(id, 100)).await;
        mine_done(&mut dan, ArchiveAction::Hide, one_row(id, 103)).await;
        // For anyone else the first row is an opener and nothing more, and the row with no
        // thread on it goes, as it did
        for c in [&mut bea, &mut ann] {
            assert_eq!(page(c, id, "").await.0, [neutral(100, 1)]);
            let AccountReply::ArchivePage { rows, .. } = asks(c, in_thread(false, "100")).await
            else {
                panic!()
            };
            assert!(rows.iter().any(|r| r.body == "a reply"), "{rows:?}");
            // A search must not tell what is under it either
            for words in ["first", "Secret", "dan first", "thread"] {
                let hits = found(c, id, words).await;
                assert!(hits.is_empty(), "{words}: {hits:?}");
            }
            let AccountReply::ArchivePage { rows, .. } = asks(c, in_thread(true, "")).await else {
                panic!()
            };
            assert!(rows.is_empty(), "a pin of nothing: {rows:?}");
        }
        // Its author still has it all
        let (mine, _) = page(&mut dan, id, "").await;
        let row = mine.iter().find(|r| r.id == "100").unwrap();
        assert_eq!(
            (row.body.as_str(), row.thread_name.as_str()),
            ("the first post", "Secret title")
        );
        assert!(row.hidden && row.mine && row.pinned);
        assert_eq!(found(&mut dan, id, "secret").await.len(), 1);

        // Deleted, the worker leaves the same behind, and takes the plain row whole
        for one in [100, 103] {
            mine_done(&mut dan, ArchiveAction::Delete, one_row(id, one)).await;
        }
        assert_eq!(tidied(&state).await, 1, "the plain row");
        assert!(row_at(&state, 601, 0, 103).await.is_none());
        let row = row_at(&state, 601, 0, 100).await.unwrap();
        assert_eq!(row.thread_name.as_deref(), Some("Thread"));
        assert_eq!(
            (row.author, row.name.as_str(), row.body.as_str()),
            (None, "", "")
        );
        assert_eq!(
            (row.reply_to, row.reactions, row.pinned),
            (None, None, false)
        );
        assert_eq!(row.replies, 1);
        // The others' replies are not touched: the control
        assert_eq!(row_at(&state, 601, 100, 101).await.unwrap().body, "a reply");
        assert_eq!(page(&mut bea, id, "").await.0, [neutral(100, 1)]);
    }

    /// Whoever wrote it: this wish goes on covering a row it has made neutral, and the
    /// worker must see that it is done.
    #[tokio::test]
    async fn a_delete_of_whoever_wrote_it_settles_on_a_threads_first_post() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (_ann, _, run) = filing(&state).await;
        let first = 5000i64;
        // Past a batch, or a worker that matches them again never ends
        let n = crate::accounts::archive::BATCH + 1;
        sql(
            &state,
            &format!(
                "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i + 1 < {n})
                     INSERT INTO voipc_archive (channel, thread, dc_id, author_dc_id, author_name, body, thread_name, import_id)
                     SELECT 601, 0, {first} + i, 7, 'dan', 'words', 'a title', {run} FROM s"
            ),
        )
        .await;
        wish(&state, 0, first, first + n, true).await;
        let done = tokio::time::timeout(Duration::from_secs(60), tidied(&state)).await;
        assert_eq!(done.expect("the worker comes to an end"), 0);
        let row = row_at(&state, 601, 0, first + 1).await.unwrap();
        assert_eq!(row.thread_name.as_deref(), Some("Thread"));
        assert_eq!((row.author, row.body.as_str()), (None, ""));
        assert_eq!(
            rows_here(&state).await,
            n,
            "all still there, for their replies"
        );
    }

    /// Dan's message, Carol's thread on it, and Discord fills in the title from his words.
    /// His taking the row back holds on every delta, whoever the thread says started it.
    #[tokio::test]
    async fn a_title_taken_back_stays_back_when_someone_else_owns_the_thread() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let title = "My diagnosis is X";
        let rows = vec![a_row(100, 7, title), a_row(110, 7, "another of his")];
        acked(&mut ann, run, 601, None, 110, rows).await;
        let rows = vec![owned(100, 601, 8, title, 3), owned(110, 601, 8, title, 1)];
        threads(&mut ann, run, rows).await;
        let id = lounge(&state).await;
        let mut dan = standing(&state, "dan", 7, id).await;
        let mut carol = standing(&state, "carol", 8, id).await;
        assert_eq!(
            mine_done(&mut dan, ArchiveAction::Delete, ArchiveScope::Everything).await,
            2
        );
        // A delta that comes before the worker leaves it what the worker needs
        threads(&mut ann, run, vec![owned(110, 601, 8, title, 2)]).await;
        assert_eq!(tidied(&state).await, 0, "no row went");

        // Carol on the member list, and Carol anonymised
        for (owner, replies) in [(Some(8), 5), (None, 6)] {
            let rows = vec![
                ImportThread {
                    owner,
                    ..a_thread(100, 601, title, replies)
                },
                ImportThread {
                    owner,
                    ..a_thread(110, 601, title, replies)
                },
            ];
            threads(&mut ann, run, rows).await;
            for root in [100, 110] {
                let row = row_at(&state, 601, 0, root).await.unwrap();
                assert_eq!(row.thread_name.as_deref(), Some("Thread"));
                assert_eq!((row.author, row.name.as_str()), (None, ""));
                assert_eq!((row.body.as_str(), row.replies), ("", replies as i32));
            }
            for c in [&mut dan, &mut carol] {
                let want = [neutral(110, replies), neutral(100, replies)];
                assert_eq!(page(c, id, "").await.0, want);
                assert!(found(c, id, "diagnosis").await.is_empty());
            }
        }
    }

    /// The other order (W2-8): Dan's message goes, the worker takes its row, and only then
    /// does Carol open a thread on it. The delta's frame names Carol, not Dan, and the
    /// title Discord gives it may be his words.
    #[tokio::test]
    async fn a_title_on_a_message_taken_back_before_its_thread_opened_stays_back() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let title = "My diagnosis is X";
        let rows = vec![a_row(100, 7, title), a_row(300, 9, "a film")];
        acked(&mut ann, run, 601, None, 300, rows).await;
        let id = lounge(&state).await;
        let mut dan = standing(&state, "dan", 7, id).await;
        assert_eq!(
            mine_done(&mut dan, ArchiveAction::Delete, ArchiveScope::Everything).await,
            1
        );
        assert_eq!(
            tidied(&state).await,
            1,
            "his row, whole: no thread on it yet"
        );
        assert!(row_at(&state, 601, 0, 100).await.is_none());

        let rows = vec![
            owned(100, 601, 8, title, 2),
            // The controls: a thread on Bea's message, and one on a message this run has
            // not reached yet, which Dan's wish covers by its id alone
            owned(300, 601, 8, "Movie night", 1),
            owned(400, 601, 8, "New one", 1),
        ];
        assert_eq!(threads(&mut ann, run, rows).await, (2, 1));
        let row = row_at(&state, 601, 0, 100).await.unwrap();
        assert_eq!(row.thread_name.as_deref(), Some("Thread"));
        assert_eq!(
            (row.author, row.name.as_str(), row.body.as_str()),
            (None, "", "")
        );
        assert_eq!(row.replies, 2);
        let control = row_at(&state, 601, 0, 300).await.unwrap();
        assert_eq!(control.thread_name.as_deref(), Some("Movie night"));
        acked(&mut ann, run, 601, None, 400, vec![a_row(400, 9, "new")]).await;
        let control = row_at(&state, 601, 0, 400).await.unwrap();
        assert_eq!(control.thread_name.as_deref(), Some("New one"));
        assert_eq!(control.author, Some(9));
        let mut bea = standing(&state, "bea", 9, id).await;
        assert!(found(&mut bea, id, "diagnosis").await.is_empty());
    }

    /// W2-25: a delta opens a thread on a message of the run before. Its undo takes the
    /// thread off that message again, name and count, and leaves the message.
    #[tokio::test]
    async fn undoing_a_delta_takes_its_thread_off_an_earlier_runs_message() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, first) = filing(&state).await;
        let rows = vec![a_row(100, 8, "let's talk"), a_row(200, 8, "a film")];
        acked(&mut ann, first, 601, None, 200, rows).await;
        // The control: a thread the first run brought
        threads(&mut ann, first, vec![owned(200, 601, 8, "Movie night", 1)]).await;
        acked(
            &mut ann,
            first,
            601,
            Some(200),
            201,
            vec![a_row(201, 9, "yes")],
        )
        .await;
        end(&mut ann, first).await;

        let delta = begin(&mut ann, &secret).await;
        assert!(channels(&mut ann, delta, vec![a_channel(601, "lounge")])
            .await
            .is_empty());
        threads(&mut ann, delta, vec![owned(100, 601, 8, "Talk", 1)]).await;
        acked(
            &mut ann,
            delta,
            601,
            Some(100),
            101,
            vec![a_row(101, 9, "sure")],
        )
        .await;
        let row = row_at(&state, 601, 0, 100).await.unwrap();
        assert_eq!((row.thread_name.as_deref(), row.replies), (Some("Talk"), 1));
        end(&mut ann, delta).await;
        undo_all(&mut ann, delta).await;
        tidied(&state).await;

        let row = row_at(&state, 601, 0, 100).await.unwrap();
        assert_eq!((row.thread_name.as_deref(), row.replies), (None, 0));
        assert_eq!(row.body, "let's talk");
        assert!(row_at(&state, 601, 100, 101).await.is_none());
        let control = row_at(&state, 601, 0, 200).await.unwrap();
        assert_eq!(
            (control.thread_name.as_deref(), control.replies),
            (Some("Movie night"), 1)
        );
        assert_eq!(row_at(&state, 601, 200, 201).await.unwrap().body, "yes");
    }

    /// A new run files every thread again, first: what its own message's frame then finds
    /// has to go the same way as what the worker left, in a channel and in a forum post.
    #[tokio::test]
    async fn a_title_taken_back_stays_back_through_an_undo_and_a_new_run() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, run) = filing(&state).await;
        let title = "My diagnosis is X";
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, title)]).await;
        threads(&mut ann, run, vec![owned(100, 601, 8, title, 3)]).await;
        wish(&state, 7, 0, i64::MAX, true).await;
        tidied(&state).await;
        end(&mut ann, run).await;
        undo_all(&mut ann, run).await;
        tidied(&state).await;
        assert_eq!(rows_here(&state).await, 0);

        let run = begin(&mut ann, &secret).await;
        assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
            .await
            .is_empty());
        let filed = vec![
            owned(100, 601, 8, title, 3),
            owned(200, 601, 8, "A post by Dan", 1),
            owned(300, 601, 8, "Movie night", 1),
        ];
        threads(&mut ann, run, filed.clone()).await;
        let rows = vec![a_row(100, 7, title), a_row(300, 9, "a film")];
        assert_eq!(acked(&mut ann, run, 601, None, 300, rows).await, (1, 1));
        let rows = vec![a_row(200, 7, "the post"), a_row(201, 9, "a reply")];
        assert_eq!(
            acked(&mut ann, run, 601, Some(200), 201, rows).await,
            (1, 1)
        );
        // And so it stays, on a delta too
        for _ in 0..2 {
            for root in [100, 200] {
                let row = row_at(&state, 601, 0, root).await.unwrap();
                assert_eq!(row.thread_name.as_deref(), Some("Thread"));
                assert_eq!((row.author, row.body.as_str()), (None, ""));
            }
            threads(&mut ann, run, filed.clone()).await;
        }
        assert_eq!(row_at(&state, 601, 200, 201).await.unwrap().body, "a reply");
        let control = row_at(&state, 601, 0, 300).await.unwrap();
        assert_eq!(control.thread_name.as_deref(), Some("Movie night"));
        assert_eq!((control.author, control.body.as_str()), (Some(9), "a film"));
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 500, id).await;
        let rows = page(&mut bea, id, "").await.0;
        assert_eq!(rows[1..], [neutral(200, 1), neutral(100, 3)]);
        assert!(found(&mut bea, id, "diagnosis").await.is_empty());
        assert!(found(&mut bea, id, "post").await.is_empty());
    }

    /// The control for both of those: with nothing taken back, a title is Discord's to
    /// change, and someone else's wish takes nothing that is not theirs.
    #[tokio::test]
    async fn a_thread_nobody_took_back_goes_on_following_discord() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "words")]).await;
        let rows = vec![
            owned(100, 601, 8, "First", 3),
            owned(90, 601, 8, "Bare", 1),
            // A name like the neutral one is no taking back while it has an owner
            owned(95, 601, 8, "Thread", 1),
        ];
        threads(&mut ann, run, rows).await;
        wish(&state, 9, 0, i64::MAX, true).await;
        let rows = vec![a_row(101, 9, "not a root")];
        assert_eq!(acked(&mut ann, run, 601, None, 101, rows).await, (0, 1));
        assert!(row_at(&state, 601, 0, 101).await.is_none(), "none made");

        let rows = vec![
            owned(100, 601, 8, "Second", 4),
            owned(90, 601, 8, "Bare too", 2),
            owned(95, 601, 8, "Named now", 2),
        ];
        threads(&mut ann, run, rows).await;
        let row = row_at(&state, 601, 0, 100).await.unwrap();
        assert_eq!(row.thread_name.as_deref(), Some("Second"));
        assert_eq!((row.author, row.body.as_str()), (Some(7), "words"));
        assert_eq!(row.replies, 4);
        for (root, name) in [(90, "Bare too"), (95, "Named now")] {
            let row = row_at(&state, 601, 0, root).await.unwrap();
            assert_eq!(row.thread_name.as_deref(), Some(name));
            assert_eq!((row.author, row.replies), (Some(8), 2));
        }
    }

    /// An anonymised row or a webhook's has no id on it, and words: not the thread owner's.
    #[tokio::test]
    async fn a_threads_owner_does_not_take_a_row_with_words_and_no_id() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let no_id = |id: u64, body: &str| ImportMessage {
            author: None,
            author_name: "Former member".into(),
            ..a_row(id, 1, body)
        };
        // The message first; the thread first, then a delta; a picture and no words
        acked(&mut ann, run, 601, None, 100, vec![no_id(100, "theirs")]).await;
        threads(&mut ann, run, vec![owned(100, 601, 8, "Title", 1)]).await;
        threads(&mut ann, run, vec![owned(110, 601, 8, "Title", 1)]).await;
        acked(&mut ann, run, 601, None, 110, vec![no_id(110, "theirs")]).await;
        threads(&mut ann, run, vec![owned(110, 601, 8, "Title", 1)]).await;
        acked(&mut ann, run, 601, None, 120, vec![no_id(120, "")]).await;
        threads(&mut ann, run, vec![owned(120, 601, 8, "Title", 1)]).await;
        // The control: a root with no message is hers
        threads(&mut ann, run, vec![owned(130, 601, 8, "Hers", 1)]).await;
        for (root, body) in [(100, "theirs"), (110, "theirs"), (120, "")] {
            let row = row_at(&state, 601, 0, root).await.unwrap();
            assert_eq!(row.author, None, "{root}");
            assert_eq!(
                (row.name.as_str(), row.body.as_str()),
                ("Former member", body)
            );
            assert_eq!(row.thread_name.as_deref(), Some("Title"));
        }
        assert_eq!(row_at(&state, 601, 0, 130).await.unwrap().author, Some(8));

        let id = lounge(&state).await;
        let mut carol = standing(&state, "carol", 8, id).await;
        let mine_here: Vec<(String, bool)> = page(&mut carol, id, "")
            .await
            .0
            .into_iter()
            .map(|r| (r.id, r.mine))
            .collect();
        let want = [
            ("130", true),
            ("120", false),
            ("110", false),
            ("100", false),
        ]
        .map(|(id, mine)| (id.to_string(), mine));
        assert_eq!(mine_here, want);
        // Her Delete all reaches her own and none of theirs
        assert_eq!(
            mine_done(&mut carol, ArchiveAction::Delete, ArchiveScope::Everything).await,
            1
        );
        tidied(&state).await;
        for root in [100, 110] {
            let row = row_at(&state, 601, 0, root).await.unwrap();
            assert_eq!(row.body, "theirs");
        }
        let row = row_at(&state, 601, 0, 130).await.unwrap();
        assert_eq!(row.thread_name.as_deref(), Some("Thread"));
    }

    /// How a driver takes back a title it cannot say the author of: a first message it did
    /// not send, by someone who left. Filed neutral, a root with no words is that for good.
    #[tokio::test]
    async fn a_root_with_no_words_filed_neutral_stays_neutral() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        threads(&mut ann, run, vec![owned(100, 601, 8, "Their words", 3)]).await;
        threads(&mut ann, run, vec![a_thread(100, 601, "Thread", 3)]).await;
        threads(&mut ann, run, vec![owned(100, 601, 8, "Their words", 4)]).await;
        let row = row_at(&state, 601, 0, 100).await.unwrap();
        assert_eq!(row.thread_name.as_deref(), Some("Thread"));
        assert_eq!((row.author, row.replies), (None, 4));
        // A row with words stays its author's: only the name goes
        acked(&mut ann, run, 601, None, 110, vec![a_row(110, 9, "words")]).await;
        threads(&mut ann, run, vec![owned(110, 601, 8, "Title", 1)]).await;
        threads(&mut ann, run, vec![a_thread(110, 601, "Thread", 1)]).await;
        let row = row_at(&state, 601, 0, 110).await.unwrap();
        assert_eq!(row.thread_name.as_deref(), Some("Thread"));
        assert_eq!((row.author, row.body.as_str()), (Some(9), "words"));
    }

    #[tokio::test]
    async fn a_session_is_not_told_of_its_own_stopped_run_as_someone_elses() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, run) = running(&state).await;
        let facts = |r: AccountReply| match r {
            AccountReply::Admin(AdminReply::ImportFacts { facts }) => facts,
            other => panic!("{other:?}"),
        };
        // A Stop sends no frame: this is all the relay knows of one
        let own = facts(op(&mut ann, AdminOp::ImportFacts, None).await);
        assert_eq!(own.running, None);
        assert_eq!(own.unfinished, Some((run, GUILD.to_string())));
        let (mut zed, _, _) = admin_account(&state, "zed").await;
        let other = facts(op(&mut zed, AdminOp::ImportFacts, None).await);
        assert_eq!(other.running, Some(run), "the control: someone else's");
        // And the relay takes it up
        assert_eq!(begin_again(&mut ann, &secret).await, run);
    }

    /// As `begin`, of a run that may be there already.
    async fn begin_again(c: &mut Client, secret: &[u8]) -> i64 {
        match op(c, begin_op(GUILD), Some(code(secret))).await {
            AccountReply::Admin(AdminReply::ImportBegun { run, .. }) => run,
            AccountReply::Admin(AdminReply::ImportBackingUp { run }) => {
                assert_eq!(begun(c).await.0, run);
                run
            }
            other => panic!("not begun: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_look_alike_does_not_take_a_name_from_whoever_has_it() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        // Older ids first, as Discord's list comes
        let rows = vec![
            member(1001, "_alice", &[]),
            member(1002, ".alice", &[]),
            member(1003, "-alice", &[]),
            member(1004, "alice", &[]),
        ];
        members(&mut ann, run, rows).await;
        let id_of = |dc_id: u64| relay_of(&state).placeholder_id(dc_id);
        assert_eq!(account(&state, "alice").await.id, id_of(1004));
        assert_eq!(account(&state, "alice-1001").await.id, id_of(1001));
        assert_eq!(account(&state, "alice-1002").await.id, id_of(1002));
        assert_eq!(account(&state, "alice-1003").await.id, id_of(1003));
        // A dotted name is read as it reads, and these two stay first come
        let rows = vec![member(1005, "a.b", &[]), member(1006, "a_b", &[])];
        members(&mut ann, run, rows).await;
        assert_eq!(account(&state, "a_b").await.id, id_of(1005));
        assert_eq!(account(&state, "a_b-1006").await.id, id_of(1006));
    }

    /// `ArchiveMine` goes by what is linked: this only widens what a ban takes.
    #[tokio::test]
    async fn a_bans_removal_reaches_the_rows_of_someone_who_took_discord_off() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = vec![member(7, "eve", &[]), member(8, "dee", &[])];
        members(&mut ann, run, rows).await;
        let (mut eve, _) = come(&state, &subject, 7, &["eve"]).await.unwrap();
        come(&state, &subject, 8, &["dee"]).await.unwrap();
        let recent = at_ms(now_ms() - 600_000);
        let rows = vec![
            a_row(recent, 7, "hers"),
            a_row(recent + 1, 8, "dee's"),
            a_row(recent + 2, 9, "another's"),
        ];
        acked(&mut ann, run, 601, None, recent + 2, rows).await;
        let id = lounge(&state).await;
        let mut bea = standing(&state, "bea", 500, id).await;
        unlink(&state, "eve", 7).await;
        let r = mine(&mut eve, ArchiveAction::Hide, ArchiveScope::Everything).await;
        assert!(refusal_of(&r).contains("Link your Discord"), "{r:?}");

        let removed = |name: &str| AdminOp::RemovePosts {
            name: name.into(),
            window_secs: 3600,
        };
        let ban = |who: [u8; 16], name: &'static str| {
            let state = state.clone();
            async move {
                crate::bans::add(
                    &state,
                    crate::bans::Target::Account(who),
                    name,
                    "selling pills",
                    "someone",
                    None,
                )
                .await
                .unwrap();
            }
        };
        ban(account(&state, "eve").await.id.0, "eve").await;
        let r = op(&mut ann, removed("eve"), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PostsRemoved { .. })),
            "{r:?}"
        );
        assert_eq!(reads(&mut bea, id).await, ["another's", "dee's"]);
        let rows = modlog(&mut ann).await;
        let row = rows.iter().find(|r| r.action == "remove_posts").unwrap();
        assert_eq!(row.detail, "0 kept messages, last hour, 1 imported");

        // Still linked, both say the same id: counted once
        ban(account(&state, "dee").await.id.0, "dee").await;
        let r = op(&mut ann, removed("dee"), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PostsRemoved { .. })),
            "{r:?}"
        );
        assert_eq!(reads(&mut bea, id).await, ["another's"]);
        let rows = modlog(&mut ann).await;
        let row = rows.iter().find(|r| r.action == "remove_posts").unwrap();
        assert_eq!(row.detail, "0 kept messages, last hour, 1 imported");
    }

    /// The Banned filter is `*`'s: being on it must not name anyone.
    #[tokio::test]
    async fn a_row_that_turned_out_banned_keeps_none_of_their_names() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        let mallory = ImportMember {
            shown_as: "Nick".into(),
            ..member(1001, "mallory", &[])
        };
        members(&mut ann, run, vec![mallory]).await;
        let was = relay_of(&state).placeholder_id(1001);
        assert_eq!(bans(&mut ann, run, &[1001]).await, (0, 1, vec![]));
        assert!(relay_of(&state)
            .store()
            .user_by_username("mallory")
            .await
            .unwrap()
            .is_none());
        let now = account(&state, "dc-1001").await;
        assert_eq!(now.id, was);
        assert_eq!(now.display_name, "dc-1001");
        assert_eq!(now.status, l4f_accounts::model::UserStatus::Disabled);
        let held = relay_of(&state)
            .store()
            .credential(&Kind::Discord.credential_kind(), b"1001")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(held.name, "dc-1001");
        // Sent again, it is settled
        assert_eq!(bans(&mut ann, run, &[1001]).await, (0, 0, vec![]));

        // Its name taken: the one nobody can tell in advance
        members(&mut ann, run, vec![member(1002, "morgan", &[])]).await;
        chose_before(&state, "dc-1002").await;
        assert_eq!(bans(&mut ann, run, &[1002]).await, (0, 1, vec![]));
        let keyed = relay_of(&state).placeholder_id(1002).0;
        let second = format!("dc-1002-{:02x}{:02x}", keyed[0], keyed[1]);
        let morgan = account(&state, &second).await;
        assert_eq!(morgan.id, relay_of(&state).placeholder_id(1002));
        assert_eq!(morgan.display_name, second);

        // Both taken: disabled all the same, and the owner is told
        members(&mut ann, run, vec![member(1003, "nell", &[])]).await;
        let keyed = relay_of(&state).placeholder_id(1003).0;
        chose_before(&state, "dc-1003").await;
        chose_before(&state, &format!("dc-1003-{:02x}{:02x}", keyed[0], keyed[1])).await;
        let r = op(
            &mut ann,
            AdminOp::ImportBans {
                run,
                bans: vec![ImportBan { dc_id: 1003 }],
            },
            None,
        )
        .await;
        let AccountReply::Admin(AdminReply::ImportBansDone {
            converted,
            names_kept,
            ..
        }) = r
        else {
            panic!("{r:?}")
        };
        assert_eq!((converted, names_kept), (1, vec!["nell".to_string()]));
        let nell = account(&state, "nell").await;
        assert_eq!(nell.status, l4f_accounts::model::UserStatus::Disabled);
    }

    #[tokio::test]
    async fn undoing_a_delta_undoes_the_bans_it_turned_waiting_rows_into() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, first) = running(&state).await;
        let rows = vec![member(1001, "waits", &[]), member(1002, "stays", &[])];
        members(&mut ann, first, rows).await;
        end(&mut ann, first).await;
        let delta = begin(&mut ann, &secret).await;
        assert_eq!(bans(&mut ann, delta, &[1001]).await, (0, 1, vec![]));
        end(&mut ann, delta).await;

        let got = op(&mut ann, AdminOp::ImportUndoPreview { run: delta }, None).await;
        let AccountReply::Admin(AdminReply::ImportUndoPreview { counts, .. }) = got else {
            panic!("{got:?}")
        };
        assert_eq!(counts.placeholders, 1, "the dialog says so");
        let all = undo_all(&mut ann, delta).await;
        assert_eq!(all.accounts, 1);
        assert!(relay_of(&state)
            .store()
            .user_by_username("dc-1001")
            .await
            .unwrap()
            .is_none());
        // The first run's stay: the control
        account(&state, "stays").await;
        tidied(&state).await;

        // The next import makes them again
        let next = begin(&mut ann, &secret).await;
        let done = members(&mut ann, next, vec![member(1001, "waits", &[])]).await;
        assert_eq!(done.made, 1, "{done:?}");
        let again = account(&state, "waits").await;
        assert_eq!(again.status, l4f_accounts::model::UserStatus::Active);
    }

    #[tokio::test]
    async fn holding_the_name_of_a_banned_row_does_not_stop_it() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        chose_before(&state, "dc-1001").await;
        let squatter = account(&state, "dc-1001").await;
        assert_eq!(bans(&mut ann, run, &[1001]).await, (1, 0, vec![]));
        let id = relay_of(&state).placeholder_id(1001);
        assert_eq!(linked_to(&state, 1001).await, Some(id));
        let row = relay_of(&state)
            .store()
            .user_by_id(id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, l4f_accounts::model::UserStatus::Disabled);
        assert!(row.username.starts_with("dc-1001-"), "{}", row.username);
        assert!(row.username.len() <= 27);
        // The one who got there first keeps theirs: this names nobody and bans nobody
        let still = account(&state, "dc-1001").await;
        assert_eq!(still.id, squatter.id);
        assert_eq!(still.status, l4f_accounts::model::UserStatus::Active);
        // The longest a snowflake makes still fits a name
        let at_most = relay_of(&state).placeholder_id(i64::MAX as u64).0;
        let name = format!("dc-{}-{:02x}{:02x}", i64::MAX, at_most[0], at_most[1]);
        assert!(name.len() <= 27 && name.len() <= 32, "{name}");
    }

    /// A hide changes who reads, so nothing is to go; saying a thing twice changes nothing.
    #[tokio::test]
    async fn a_hide_wakes_no_worker_and_saying_it_again_writes_nothing() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = filing(&state).await;
        acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "his")]).await;
        let id = lounge(&state).await;
        let mut dan = standing(&state, "dan", 7, id).await;
        let everything = || ArchiveScope::Everything;
        let relay = relay_of(&state);
        while kicked(relay) {}
        // What only a reload of the table would find
        let behind = |who: i64| {
            format!(
                "INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at) \
                     VALUES ({who}, 0, 0, 1, FALSE, 1)"
            )
        };
        let read_again = |who: i64| relay.wishes().contains_key(&who);

        mine_done(&mut dan, ArchiveAction::Hide, everything()).await;
        assert!(!kicked(relay), "nothing is to go");
        assert!(read_again(7), "and it holds at once");

        sql(&state, &behind(901)).await;
        mine_done(&mut dan, ArchiveAction::Hide, everything()).await;
        assert!(!read_again(901), "said already: nothing read again");
        assert!(!kicked(relay));
        // The control: something new is read
        mine_done(&mut dan, ArchiveAction::Hide, one_row(id, 100)).await;
        assert!(read_again(901));

        mine_done(&mut dan, ArchiveAction::Show, everything()).await;
        assert!(!kicked(relay));
        assert!(!relay.wishes().contains_key(&7), "and it holds at once");
        // Nothing left to take back
        sql(&state, &behind(902)).await;
        mine_done(&mut dan, ArchiveAction::Show, everything()).await;
        assert!(!read_again(902));

        mine_done(&mut dan, ArchiveAction::Delete, everything()).await;
        assert!(kicked(relay), "something is to go");
        mine_done(&mut dan, ArchiveAction::Delete, everything()).await;
        assert!(!kicked(relay), "said already");
        // A hide under a delete softens nothing, and so says nothing new either
        mine_done(&mut dan, ArchiveAction::Hide, everything()).await;
        assert!(!kicked(relay));
        assert!(relay.wishes()[&7].iter().any(|w| w.erase));
    }

    #[tokio::test]
    async fn the_wishes_come_in_pages_that_fit_and_say_nothing_to_the_log() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, _) = admin_account(&state, "ann").await;
        let wishes = |r: AccountReply| match r {
            AccountReply::Admin(AdminReply::ArchiveWishes { rows, more }) => (rows, more),
            other => panic!("{other:?}"),
        };
        let none = op(&mut ann, AdminOp::ArchiveWishes { after: None }, None).await;
        assert_eq!(wishes(none), (vec![], false));
        let before = modlog(&mut ann).await.len();

        sql(
            &state,
            "INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at) VALUES
                 (0, 601, 15, 15, TRUE, 1),
                 (7, 0, 0, 9, FALSE, 1),
                 (7, 0, 5, 5, TRUE, 1),
                 (7, 601, 0, 9223372036854775807, FALSE, 1),
                 (8, 0, 0, 9223372036854775807, TRUE, 1)",
        )
        .await;
        let all = op(&mut ann, AdminOp::ArchiveWishes { after: None }, None).await;
        let (rows, more) = wishes(all);
        assert!(!more);
        let key = |r: &voipc_protocol::types::ArchiveWish| (r.author, r.channel, r.low, r.high);
        assert_eq!(
            rows.iter().map(key).collect::<Vec<_>>(),
            [
                (7, 0, 0, 9),
                (7, 0, 5, 5),
                (7, 601, 0, i64::MAX as u64),
                (8, 0, 0, i64::MAX as u64),
            ],
            "by author, and whoever-wrote-it is the relay's to hold"
        );
        assert_eq!(
            rows.iter().map(|r| r.erase).collect::<Vec<_>>(),
            [false, true, false, true]
        );
        // Past a row in the middle of one author's
        let after = Some(rows[1].clone());
        let past = op(&mut ann, AdminOp::ArchiveWishes { after }, None).await;
        assert_eq!(wishes(past).0, rows[2..]);

        // A worst page fits a frame, and nothing falls between two
        let top = i64::MAX - 5000;
        sql(
            &state,
            &format!(
                "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i < 1000)
                     INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at)
                     SELECT {top} + i, {top} + i, {top} + i, {top} + i, TRUE, 1 FROM s"
            ),
        )
        .await;
        let after = rows.last().cloned();
        let r = op(&mut ann, AdminOp::ArchiveWishes { after }, None).await;
        let frame = ServerMessage::Account(r.clone());
        encode_server_msg(&frame).expect("fits a frame");
        let (page, more) = wishes(r);
        assert_eq!((page.len(), more), (1000, true));
        let after = page.last().cloned();
        let r = op(&mut ann, AdminOp::ArchiveWishes { after }, None).await;
        let (page, more) = wishes(r);
        assert_eq!((page.len(), more), (1, false));

        assert_eq!(modlog(&mut ann).await.len(), before, "a read, with no row");
    }

    /// Signed in with what a claim left: a device key, no password, no code.
    async fn remembered(
        state: &Arc<ServerState>,
        mut c: Client,
        signed: &voipc_crypto::account::SignedIn,
        name: &str,
    ) -> Client {
        use voipc_crypto::account::DeviceEnrol;
        let (enrol, ask) = DeviceEnrol::start(signed.relay_id);
        c.send(&ask).await;
        let ServerMessage::Account(r) = c.expect("challenge", |m| reply(m).is_some()).await else {
            unreachable!()
        };
        c.send(&enrol.on_reply(&r).unwrap()).await;
        assert!(matches!(
            c.expect("added", |m| reply(m).is_some()).await,
            ServerMessage::Account(AccountReply::DeviceAdded)
        ));
        drop(c);
        let (mut m, first) = SignIn::start(
            name,
            Method::Device {
                key: enrol.key,
                relay_id: signed.relay_id,
                dek: signed.vault.dek(),
            },
            PROTOCOL_VERSION,
            APP_VERSION,
        );
        m.bind(Binding::Tls(TEST_BIND));
        let mut c = open_raw(state, &first).await;
        drive(&mut c, &mut m).await.unwrap();
        c
    }

    /// Asks to turn codes on, with the code right: what the relay says of that.
    async fn codes_on(c: &mut Client) -> (AccountReply, String, String) {
        c.send(&ClientMessage::Account(AccountRequest::TotpSetup))
            .await;
        let ServerMessage::Account(AccountReply::TotpSetup { secret, sealed, .. }) =
            c.expect("TotpSetup", |m| reply(m).is_some()).await
        else {
            panic!("TotpSetup")
        };
        let key = l4f_accounts::totp::base32_decode(&secret).unwrap();
        let code = format!(
            "{:06}",
            l4f_accounts::totp::code_at(&key, l4f_accounts::util::now() / 30)
        );
        c.send(&ClientMessage::Account(AccountRequest::TotpEnable {
            sealed: sealed.clone(),
            code: code.clone(),
        }))
        .await;
        let ServerMessage::Account(r) = c.expect("answer", |m| reply(m).is_some()).await else {
            unreachable!()
        };
        (r, code, sealed)
    }

    /// Someone back the next day on a remembered device: the owner's OK waits for their
    /// codes, and the way to those must not ask for a password they do not have.
    #[tokio::test]
    async fn someone_who_came_from_discord_can_turn_codes_on_from_a_remembered_device() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, run) = running(&state).await;
        roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
        members(&mut ann, run, vec![member(1001, "dan", &[11])]).await;
        let (c, signed) = come(&state, &subject, 1001, &["dan"]).await.unwrap();
        let mut c = remembered(&state, c, &signed, "dan").await;
        let dan = account(&state, "dan").await;
        let r = op(
            &mut ann,
            AdminOp::PowerAnswer {
                id: dan.id.0,
                group: "mods-power".into(),
                grant: true,
            },
            Some(code(&secret)),
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
            "{r:?}"
        );
        settled(&mut c).await;
        let power = |state: &ServerState| {
            let sid = sid_of(state, dan.id.0);
            let session = state.sessions.get(&sid).unwrap();
            session.can(Powers::KICK)
        };
        assert!(!power(&state), "it waits for codes");

        let (r, code_now, sealed) = codes_on(&mut c).await;
        let AccountReply::Error { request, reason } = r else {
            panic!("{r:?}")
        };
        assert_eq!(request, "TotpEnable");
        assert_eq!(
            reason,
            "Confirm it's you with a provider you have linked first."
        );
        assert!(!power(&state));

        prove_with_discord(&state, &mut c).await;
        c.send(&ClientMessage::Account(AccountRequest::TotpEnable {
            sealed,
            code: code_now,
        }))
        .await;
        let msg = c.expect("TotpEnabled", |m| reply(m).is_some()).await;
        assert!(
            matches!(
                msg,
                ServerMessage::Account(AccountReply::TotpEnabled { .. })
            ),
            "{msg:?}"
        );
        settled(&mut c).await;
        assert!(power(&state), "the owner's OK, in effect");
    }

    /// The control for the words: someone with a password has that way, and keeps its words.
    #[tokio::test]
    async fn someone_with_a_password_is_told_to_use_it_for_codes() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (c, _, signed) = register_with(&state, "wendy").await;
        let mut c = remembered(&state, c, &signed, "wendy").await;
        let (r, _, _) = codes_on(&mut c).await;
        let AccountReply::Error { reason, .. } = r else {
            panic!("{r:?}")
        };
        assert_eq!(reason, "Sign in with your password again to turn codes on.");
    }

    /// As a channel, a category and an emote: what the owner removed here stays removed,
    /// on the next run and with its members. Starting over is an undo.
    #[tokio::test]
    async fn a_group_a_gate_names_cannot_be_deleted_under_another_spelling() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(
            &mut ann,
            run,
            vec![role(11, "Crew", 0), role(12, "Fans", 0)],
        )
        .await;
        let mut gated = a_channel(601, "gated");
        gated.see = ImportGate::Roles(vec![11]);
        assert!(channels(&mut ann, run, vec![gated]).await.is_empty());
        assert_eq!(gate_of(&state, 601).await.groups, strings(&["crew"]));

        let delete = |name: &str| AdminOp::GroupDelete { name: name.into() };
        for name in ["crew", " CREW ", "Crew"] {
            let r = op(&mut ann, delete(name), None).await;
            assert!(
                matches!(&r, AccountReply::Error { reason, .. }
                    if reason.starts_with("#gated lets in")),
                "{name:?}: {r:?}"
            );
        }
        let store = relay_of(&state).store();
        assert!(store.role_by_name("crew").await.unwrap().is_some());
        // The control: a group no gate names goes, however it is written
        let r = op(&mut ann, delete(" FANS "), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
            "{r:?}"
        );
        assert!(store.role_by_name("fans").await.unwrap().is_none());
    }

    /// Whoever may not make a step hears one refusal, whatever they name: anything else
    /// says which accounts nobody has opened and which groups exist.
    #[tokio::test]
    async fn a_step_asks_for_power_before_it_answers() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(
            &mut ann,
            run,
            vec![role(11, "Mods", discord::KICK_MEMBERS), role(12, "Crew", 0)],
        )
        .await;
        members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
        let unopened = account(&state, "dee").await.id.0;
        let (mut pat, _) = register(&state, "pat").await;
        let (_oli, opened) = register(&state, "oli").await;
        let grant = |id: [u8; 16], group: &str| AdminOp::Grant {
            id,
            group: group.into(),
        };
        let revoke = |group: &str| AdminOp::Revoke {
            id: opened.id,
            group: group.into(),
        };
        let save = |name: &str| AdminOp::GroupSave {
            create: false,
            group: GroupInfo {
                name: name.into(),
                description: String::new(),
                badge: String::new(),
                scopes: strings(&["voipc:kick"]),
                builtin: false,
            },
        };
        for step in [
            grant(unopened, "admin"),
            grant(opened.id, "admin"),
            grant(opened.id, "crew"),
            grant(opened.id, "no-such"),
            revoke("crew"),
            revoke("no-such"),
            save("crew"),
            save("no-such"),
            AdminOp::Reset2fa { id: opened.id },
        ] {
            let asked = format!("{step:?}");
            let r = op(&mut pat, step, None).await;
            assert_eq!(refusal_of(&r), "You are not allowed to do that.", "{asked}");
        }
        // The controls: who holds the power still hears what the step found
        let (mut uma, ..) = holder(&state, "uma", &["users:admin"]).await;
        let r = op(&mut uma, grant(unopened, "admin"), None).await;
        assert_eq!(refusal_of(&r), "Nobody has opened this account yet.");
        let (mut roly, ..) = holder(&state, "roly", &["roles:admin"]).await;
        let r = op(&mut roly, save("crew"), None).await;
        assert!(refusal_of(&r).contains("came from Discord"), "{r:?}");
    }

    /// A group a gate names is not deleted, and the refusal does not open what the gate
    /// closed: only someone who can see the channel hears which one.
    #[tokio::test]
    async fn a_group_delete_names_a_channel_only_to_who_can_see_it() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
        let mut gated = a_channel(601, "gated");
        gated.see = ImportGate::Roles(vec![11]);
        assert!(channels(&mut ann, run, vec![gated]).await.is_empty());
        let delete = |name: &str| AdminOp::GroupDelete { name: name.into() };

        // Their own codes are no way in
        let (mut pat, _) = register(&state, "pat").await;
        let secret = totp_on(&mut pat).await;
        settled(&mut pat).await;
        for name in ["crew", "no-such"] {
            let r = op(&mut pat, delete(name), Some(code(&secret))).await;
            assert_eq!(refusal_of(&r), "You are not allowed to do that.", "{name}");
        }

        // Who manages groups from outside the gate hears that one exists, not which
        let (mut roly, ri, secret) = holder(&state, "roly", &["roles:admin"]).await;
        let r = op(&mut roly, delete("crew"), Some(code(&secret))).await;
        let reason = refusal_of(&r);
        assert!(reason.contains("cannot see"), "{reason}");
        assert!(!reason.contains("gated"), "{reason}");
        let store = relay_of(&state).store();
        assert!(store.role_by_name("crew").await.unwrap().is_some());

        // One they can see is named ahead of it, whichever the map gives first
        let open = create(&mut ann, "open", false).await;
        let set_speakers = async |list: &[&str]| {
            let mut channels = state.channels.write().await;
            channels.get_mut(&open).unwrap().gate.speakers = strings(list);
        };
        set_speakers(&["crew"]).await;
        let r = op(&mut roly, delete("crew"), None).await;
        assert!(refusal_of(&r).starts_with("#open lets in"), "{r:?}");
        set_speakers(&[]).await;

        // The controls: inside the gate, and `*`
        give(&state, ri.id, "crew", true).await;
        let r = op(&mut roly, delete("crew"), None).await;
        assert!(refusal_of(&r).starts_with("#gated lets in"), "{r:?}");
        let r = op(&mut ann, delete("crew"), None).await;
        assert!(refusal_of(&r).starts_with("#gated lets in"), "{r:?}");
        assert!(store.role_by_name("crew").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_group_deleted_here_stays_deleted_and_is_named() {
        let (state, _db, _) = relay(RegistrationMode::Open).await;
        let (mut ann, secret, run) = running(&state).await;
        let the_roles = || {
            vec![
                role(11, "Fans", 0),
                role(12, "Mods", discord::KICK_MEMBERS),
                role(13, "Crew", 0),
            ]
        };
        roles(&mut ann, run, the_roles()).await;
        let delete = |name: &str| AdminOp::GroupDelete { name: name.into() };
        for name in ["fans", " MODS-POWER "] {
            let r = op(&mut ann, delete(name), None).await;
            assert!(
                matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
                "{r:?}"
            );
        }
        let done = roles(&mut ann, run, the_roles()).await;
        assert_eq!(done.made, 0, "not one made again");
        assert_eq!(done.skipped, ["Fans", "Mods"]);
        assert_eq!(done.updated, 2, "mods, crew: the controls");
        let store = relay_of(&state).store();
        assert!(store.role_by_name("fans").await.unwrap().is_none());
        assert!(store.role_by_name("mods-power").await.unwrap().is_none());
        assert_eq!(a_group(&state, "crew").await.badge.as_deref(), Some("Crew"));

        // Nor with its members, on the list for an OK or off it
        let rows = vec![member(1001, "dee", &[11, 12, 13])];
        members(&mut ann, run, rows).await;
        let held = groups_of(&state, "dee").await;
        assert!(!held.contains(&"fans".to_string()), "{held:?}");
        assert!(held.contains(&"mods".to_string()), "{held:?}");
        assert!(held.contains(&"crew".to_string()), "{held:?}");
        assert!(waiting(&mut ann).await.is_empty());
        // One nobody asked about is not marked: a group made by hand has no row
        group(&state, "byhand", None, &[]).await;
        let r = op(&mut ann, delete("byhand"), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
            "{r:?}"
        );
        assert_eq!(
            count(
                &state,
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_items WHERE kind IN (4, 5)"
            )
            .await,
            2
        );

        // An undo takes the marks with the run, and the next run starts over
        end(&mut ann, run).await;
        undo_all(&mut ann, run).await;
        tidied(&state).await;
        let run = begin(&mut ann, &secret).await;
        let done = roles(&mut ann, run, the_roles()).await;
        assert_eq!(done.skipped, Vec::<String>::new());
        assert_eq!(done.made, 4);
    }

    /// A group an undo kept stays in the ledger under a run that is gone. Removing it now
    /// must not leave a mark that run could never clear: no new run could begin.
    #[tokio::test]
    async fn deleting_a_group_an_undo_kept_does_not_stop_the_next_run() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let mut m = moved(&state, &subject).await;
        let gate = ChannelGate {
            groups: strings(&["crew"]),
            speakers: vec![],
        };
        let r = op(&mut m.ann, save_op(None, "byhand", true, Some(gate)), None).await;
        saved(&r);
        let all = undo_all(&mut m.ann, m.run).await;
        assert_eq!(all.groups_kept, ["crew"]);
        tidied(&state).await;
        let byhand = state
            .channels
            .read()
            .await
            .values()
            .find(|c| c.info.name == "byhand")
            .map(|c| c.info.channel_id)
            .unwrap();
        let open = ChannelGate::default();
        let step = AdminOp::GateSet {
            channel_id: byhand,
            gate: open,
        };
        op(&mut m.ann, step, None).await;
        let r = op(
            &mut m.ann,
            AdminOp::GroupDelete {
                name: "crew".into(),
            },
            None,
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
            "{r:?}"
        );
        let secret = m.secret.clone();
        let run = begin(&mut m.ann, &secret).await;
        assert_ne!(run, m.run);
        let done = roles(&mut m.ann, run, vec![role(11, "Crew", 0)]).await;
        assert_eq!(done.made, 1, "starting over brings it back");
    }

    /// The other order: a later run took that group up, and it goes while that run stands.
    /// It is that run's now: it stays deleted until that run is undone.
    #[tokio::test]
    async fn a_group_a_later_run_took_up_stays_deleted() {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let mut m = moved(&state, &subject).await;
        let gate = ChannelGate {
            groups: strings(&["crew"]),
            speakers: vec![],
        };
        let r = op(&mut m.ann, save_op(None, "byhand", true, Some(gate)), None).await;
        saved(&r);
        let all = undo_all(&mut m.ann, m.run).await;
        assert_eq!(all.groups_kept, ["crew"]);
        tidied(&state).await;
        let secret = m.secret.clone();

        let took_up = begin(&mut m.ann, &secret).await;
        let done = roles(&mut m.ann, took_up, vec![role(11, "Crew", 0)]).await;
        assert_eq!((done.made, done.updated), (0, 1));
        end(&mut m.ann, took_up).await;
        let byhand = state
            .channels
            .read()
            .await
            .values()
            .find(|c| c.info.name == "byhand")
            .map(|c| c.info.channel_id)
            .unwrap();
        let step = AdminOp::GateSet {
            channel_id: byhand,
            gate: ChannelGate::default(),
        };
        op(&mut m.ann, step, None).await;
        let delete = AdminOp::GroupDelete {
            name: "crew".into(),
        };
        let r = op(&mut m.ann, delete, None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
            "{r:?}"
        );

        let delta = begin(&mut m.ann, &secret).await;
        let done = roles(&mut m.ann, delta, vec![role(11, "Crew", 0)]).await;
        assert_eq!(done.made, 0, "not made again");
        assert_eq!(done.skipped, ["Crew"]);
        members(&mut m.ann, delta, vec![member(1002, "eve", &[11])]).await;
        let store = relay_of(&state).store();
        assert!(store.role_by_name("crew").await.unwrap().is_none());
        let held = groups_of(&state, "eve").await;
        assert!(!held.contains(&"crew".to_string()), "{held:?}");

        // Undoing what took it up clears the mark, and a new run may begin and start over
        end(&mut m.ann, delta).await;
        undo_all(&mut m.ann, delta).await;
        undo_all(&mut m.ann, took_up).await;
        tidied(&state).await;
        let run = begin(&mut m.ann, &secret).await;
        let done = roles(&mut m.ann, run, vec![role(11, "Crew", 0)]).await;
        assert_eq!(done.made, 1, "starting over brings it back");
    }

    mod whole {
        use super::*;
        use std::collections::BTreeMap;
        use std::future::Future;
        use tokio::sync::watch;
        use voipc_import::api::Api;
        use voipc_import::mock::{Mock, Scripted};
        use voipc_import::plan::{self, Choices, Here, PlannedEmote, Read};
        use voipc_import::run::{self, EmoteSink, Job, Outcome, Progress, RelayLink, Stop};

        const G: u64 = 1_190_000_000_000_000_001;
        const TALK: u64 = 1_190_000_000_000_000_200;
        const GENERAL: u64 = 1_190_000_000_000_000_210;
        const LOUNGE: u64 = 1_190_000_000_000_000_211;
        const STAFF: u64 = 1_190_000_000_000_000_212;
        const VAULT: u64 = 1_190_000_000_000_000_213;
        const TEAMS: u64 = 1_190_000_000_000_000_214;
        const NEWS: u64 = 1_190_000_000_000_000_215;
        const VOICE: u64 = 1_190_000_000_000_000_220;
        const FORUM: u64 = 1_190_000_000_000_000_230;
        const NEW_ROOM: u64 = 3_310_000_000_000_000_210;
        const NEW_HIDEOUT: u64 = 3_310_000_000_000_000_211;
        const NEW_ROLE: &str = "newrole";

        const DAN: u64 = 1_190_000_000_000_001_001;
        const EVA: u64 = 1_190_000_000_000_001_002;
        const BEA: u64 = 1_190_000_000_000_001_003;
        const FRANK: u64 = 1_190_000_000_000_001_005;
        const ZED: u64 = 1_190_000_000_000_001_099;
        const DELETED_USER: u64 = 456_226_577_798_135_808;
        const BANNED: u64 = 1_190_000_000_000_002_001;

        /// `#lounge`'s messages are this, plus 5001 to 5019.
        const M: i64 = 1_200_000_000_000_000_000;
        const LOUNGE_TOP: i64 = M + 5019;
        const LOUNGE_THREAD: i64 = M + 5005;
        const FORUM_POST: i64 = M + 6001;
        const STAFF_THREAD: i64 = 1_190_000_000_000_000_306;

        fn files_in(
            root: &std::path::Path,
            dir: &std::path::Path,
            out: &mut BTreeMap<String, Vec<u8>>,
        ) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    files_in(root, &path, out);
                } else if path.extension().is_some_and(|e| e == "json") {
                    let name = path.strip_prefix(root).unwrap().to_string_lossy();
                    out.insert(name.replace('\\', "/"), std::fs::read(&path).unwrap());
                }
            }
        }

        fn stand_in() -> Arc<Mock> {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../testkit/6-mock-discord");
            let mut files = BTreeMap::new();
            files_in(&root, &root, &mut files);
            Arc::new(Mock::new(files))
        }

        /// Cuts the connection in front of a frame this says yes to.
        type Cut = Box<dyn FnMut(&AdminOp) -> bool + Send>;

        /// The importer's way to the relay.
        struct Link<'a> {
            c: &'a mut Client,
            cut: Option<Cut>,
            told_to_slow_down: u32,
        }

        impl<'a> Link<'a> {
            fn new(c: &'a mut Client) -> Self {
                Link {
                    c,
                    cut: None,
                    told_to_slow_down: 0,
                }
            }
        }

        impl RelayLink for Link<'_> {
            fn call(
                &mut self,
                step: AdminOp,
            ) -> impl Future<Output = Result<AdminReply, Stop>> + Send {
                let cut = self.cut.as_mut().is_some_and(|cut| cut(&step));
                async move {
                    if cut {
                        return Err(Stop::Gone("The connection was cut.".into()));
                    }
                    match op(self.c, step, None).await {
                        AccountReply::Admin(reply) => Ok(reply),
                        AccountReply::Error { reason, .. } => {
                            self.told_to_slow_down += u32::from(reason.contains("slow down"));
                            Err(Stop::Said(reason))
                        }
                        other => panic!("{other:?}"),
                    }
                }
            }
        }

        /// Where emotes would go: in these tests, only a list.
        #[derive(Default)]
        struct Recorder(Vec<String>);

        impl EmoteSink for Recorder {
            fn add(
                &mut self,
                emote: &PlannedEmote,
            ) -> impl Future<Output = Result<String, String>> + Send {
                self.0.push(emote.name.clone());
                std::future::ready(Ok(emote.name.clone()))
            }
        }

        struct Wizard {
            api: Arc<Api<Arc<Mock>>>,
            read: Read,
            here: Here,
            choices: Choices,
        }

        struct Ran {
            run: i64,
            out: Outcome,
            emotes: Vec<String>,
        }

        impl Ran {
            fn finished(self) -> Self {
                assert_eq!(self.out.stopped, None);
                self
            }
        }

        struct Scene {
            state: Arc<ServerState>,
            db: TempDb,
            subject: Arc<Mutex<String>>,
            ann: Client,
            secret: Vec<u8>,
            mock: Arc<Mock>,
        }

        /// Past the relay's rate, which only costs a test time: it has a test of its own.
        fn no_rate_limit(state: &ServerState) {
            for mut s in state.sessions.iter_mut() {
                s.account_rate = voipc_relay_rate::RateLimiter::new(1e9, 1e9);
            }
        }

        async fn scene() -> Scene {
            let s = at_the_relays_own_rate().await;
            no_rate_limit(&s.state);
            s
        }

        async fn at_the_relays_own_rate() -> Scene {
            let (state, db, subject) = relay(RegistrationMode::Open).await;
            let (ann, _, secret) = admin_account(&state, "ann").await;
            Scene {
                state,
                db,
                subject,
                ann,
                secret,
                mock: stand_in(),
            }
        }

        impl Scene {
            /// What the wizard reads and starts from.
            async fn wizard(&mut self) -> Wizard {
                let api = Arc::new(Api::new(self.mock.clone()));
                let read = plan::read(&api, G).await.unwrap();
                let channels = self
                    .state
                    .channels
                    .read()
                    .await
                    .values()
                    .map(|c| (c.info.name.clone(), c.info.text))
                    .collect();
                let here = run::here_of(&mut Link::new(&mut self.ann), G, channels, vec![])
                    .await
                    .unwrap();
                let mut choices = plan::default_choices(&read, &here);
                choices.options.acknowledged = true;
                Wizard {
                    api,
                    read,
                    here,
                    choices,
                }
            }

            async fn begin(&mut self, wizard: &Wizard) -> i64 {
                let step = AdminOp::ImportBegin {
                    guild_id: G.to_string(),
                    options: wizard.choices.options.clone(),
                    backup_taken: false,
                };
                let code = code(&self.secret);
                match op(&mut self.ann, step, Some(code)).await {
                    AccountReply::Admin(AdminReply::ImportBackingUp { run }) => {
                        assert_eq!(begun(&mut self.ann).await.0, run);
                        run
                    }
                    AccountReply::Admin(AdminReply::ImportBegun { run, .. }) => run,
                    other => panic!("not begun: {other:?}"),
                }
            }

            async fn go(&mut self, wizard: Wizard) -> Ran {
                let run = self.begin(&wizard).await;
                let mut link = Link::new(&mut self.ann);
                drive(&mut link, wizard, run, Duration::ZERO).await
            }

            /// The wizard's defaults, all the way through.
            async fn whole(&mut self) -> Ran {
                let wizard = self.wizard().await;
                self.go(wizard).await.finished()
            }

            async fn cursor(&mut self, uid: u64) -> Option<u64> {
                let mut after = 0;
                loop {
                    let (rows, more) = cursors_after(&mut self.ann, after).await;
                    if let Some((_, high)) = rows.iter().find(|(u, _)| *u == uid) {
                        return Some(*high);
                    }
                    match rows.last() {
                        Some((last, _)) if more => after = *last,
                        _ => return None,
                    }
                }
            }
        }

        async fn drive(link: &mut Link<'_>, wizard: Wizard, run: i64, pace: Duration) -> Ran {
            let (_stop, stop) = watch::channel(false);
            let (progress, _seen) = watch::channel(Progress::default());
            let job = Job {
                run,
                choices: wizard.choices,
                pace,
                stop,
                progress,
            };
            let mut sink = Recorder::default();
            let out = run::run(wizard.api, link, &mut sink, &wizard.read, wizard.here, job).await;
            Ran {
                run,
                out,
                emotes: sink.0,
            }
        }

        fn name_of_row(row: &crate::accounts::archive::ArchivedRow) -> (Option<i64>, &str) {
            (row.author, row.name.as_str())
        }

        async fn rows_of(state: &ServerState, channel: u64) -> i64 {
            let q = format!(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive WHERE channel = {channel}"
            );
            count(state, &q).await
        }

        async fn rows_by(state: &ServerState, author: u64) -> i64 {
            let q = format!(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive WHERE author_dc_id = {author}"
            );
            count(state, &q).await
        }

        /// Which rows there are, whichever order they came in.
        async fn fingerprint(state: &ServerState) -> (i64, i64) {
            let sum =
                "SELECT CAST(SUM(dc_id % 1000003 + channel % 1009 + thread % 1013) AS BIGINT) \
                           FROM voipc_archive";
            (rows_here(state).await, count(state, sum).await)
        }

        async fn placeholder_of(state: &ServerState, dc_id: u64) -> bool {
            let q = format!(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders WHERE dc_id = {dc_id}"
            );
            count(state, &q).await == 1
        }

        async fn stored_report(c: &mut Client, run: i64) -> String {
            match op(c, AdminOp::ImportReport { run }, None).await {
                AccountReply::Admin(AdminReply::ImportReport { report, .. }) => report,
                other => panic!("{other:?}"),
            }
        }

        /// The names the session's list shows, in its order, with each one's category.
        async fn in_order(state: &ServerState, ann: &str) -> Vec<(String, Option<String>)> {
            let sid = sid_of(state, account(state, ann).await.id.0);
            let ServerMessage::ChannelLayout {
                categories,
                channels,
            } = crate::layout::for_session(state, sid).await
            else {
                unreachable!()
            };
            let live = state.channels.read().await;
            channels
                .iter()
                .map(|place| {
                    let name = live[&place.channel_id].info.name.clone();
                    let category = place.category.map(|id| {
                        let cat = categories.iter().find(|c| c.id == id).unwrap();
                        cat.name.clone()
                    });
                    (name, category)
                })
                .collect()
        }

        /// The plan's own list starts here: all of the fixture, through the driver.
        #[tokio::test]
        async fn full_import_of_the_fixture() {
            let mut s = scene().await;
            let ran = s.whole().await;
            let state = s.state.clone();

            // Channels in Discord's order, in its categories, text before voice
            let order = in_order(&state, "ann").await;
            let names: Vec<(&str, Option<&str>)> = order
                .iter()
                .map(|(n, c)| (n.as_str(), c.as_deref()))
                .collect();
            assert_eq!(
                names,
                [
                    ("general", Some("Talk")),
                    ("lounge", Some("Talk")),
                    ("staff", Some("Talk")),
                    ("vault", Some("Talk")),
                    ("teams", Some("Talk")),
                    ("news", Some("Talk")),
                    ("old-logs", Some("Talk")),
                    ("after-dark", Some("Talk")),
                    ("General voice", Some("Voice rooms")),
                    ("lounge-2", Some("Voice rooms")),
                    ("townhall", Some("Voice rooms")),
                    ("music", Some("Voice rooms")),
                    ("help", Some("Help")),
                    ("gallery", Some("Help")),
                ],
            );

            // Gates: open stays open, closed is closed, and nothing private came open
            assert_eq!(gate_of(&state, GENERAL).await, ChannelGate::default());
            assert_eq!(gate_of(&state, VAULT).await.groups, ["admin"]);
            let staff = gate_of(&state, STAFF).await;
            assert_eq!(staff.groups.len(), 3, "{staff:?}");
            assert!(
                staff.groups.contains(&"moderators".to_string()),
                "{staff:?}"
            );
            assert_eq!(gate_of(&state, TEAMS).await.groups.len(), 16);
            assert!(gate_of(&state, NEWS).await.groups.is_empty());
            assert_eq!(gate_of(&state, NEWS).await.speakers, ["moderators"]);
            assert!(is_private(&state, STAFF).await && is_private(&state, VAULT).await);
            assert!(!is_private(&state, GENERAL).await);

            // Accounts: who may come, and no one else
            for dc_id in [DAN, EVA, BEA, FRANK] {
                assert!(placeholder_of(&state, dc_id).await, "{dc_id}");
            }
            let everyone = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders";
            assert_eq!(count(&state, everyone).await, 8 + 3, "members and bans");
            let banned =
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders WHERE banned = TRUE";
            assert_eq!(count(&state, banned).await, 3);
            for bot_or_pending in [1_190_000_000_000_001_006u64, 1_190_000_000_000_001_007] {
                assert!(!placeholder_of(&state, bot_or_pending).await);
            }
            assert!(groups_of(&state, "dan_d")
                .await
                .contains(&"moderators".to_string()));
            assert!(ran.emotes.contains(&"pog".to_string()), "{:?}", ran.emotes);

            // Messages: every row of what is on, each in its place. `#lounge` holds 19, two
            // of them system messages. "movie night" holds 3, one saying it was started. The
            // two archived threads hold one each, and a root of their own
            assert_eq!(rows_of(&state, LOUNGE).await, 17 + 2 + 2 * 2);
            let first = row_at(&state, LOUNGE as i64, 0, M + 5001).await.unwrap();
            assert_eq!(first.body, "Welcome to the lounge.");
            assert!(first.pinned);
            assert_eq!(first.import_id, ran.run);
            let thread = row_at(&state, LOUNGE as i64, 0, LOUNGE_THREAD)
                .await
                .unwrap();
            assert_eq!(thread.thread_name.as_deref(), Some("movie night"));
            // What says a thread was started is no row, and what was said in it is
            assert!(row_at(&state, LOUNGE as i64, LOUNGE_THREAD, M + 5101)
                .await
                .is_none());
            assert!(row_at(&state, LOUNGE as i64, LOUNGE_THREAD, M + 5102)
                .await
                .is_some());
            // A forum: its post is the thread's root, and it is walked though it has no flow
            let post = row_at(&state, FORUM as i64, 0, FORUM_POST).await.unwrap();
            assert_eq!(post.thread_name.as_deref(), Some("How do I join voice?"));
            assert!(!post.body.is_empty());
            assert!(row_at(&state, VOICE as i64, 0, M + 7601).await.is_some());

            // Cursors: what was walked, and what was not
            assert_eq!(s.cursor(LOUNGE).await, Some(LOUNGE_TOP as u64));
            assert_eq!(
                s.cursor(FORUM).await,
                Some(1),
                "walked, with nothing of its own"
            );
            assert_eq!(s.cursor(STAFF).await, Some(0), "never walked");
            assert_eq!(s.cursor(LOUNGE_THREAD as u64).await, Some(M as u64 + 5103));

            // Over: it counted what it did, and took nothing it should not
            let runs =
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports WHERE finished_at IS NOT NULL";
            assert_eq!(count(&state, runs).await, 1);
            let report = stored_report(&mut s.ann, ran.run).await;
            let said: serde_json::Value = serde_json::from_str(&report).unwrap();
            // A thread's root row is the message it started from, for two of them
            let told = said["counts"]["messages"].as_i64().unwrap()
                + said["counts"]["threads"].as_i64().unwrap();
            assert_eq!(told, rows_here(&state).await + 2, "{report}");
            assert_eq!(s.mock.non_gets(), 0, "it only reads");
            // A row holds no address of Discord's
            let urls = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive \
                            WHERE attachments LIKE '%http%' OR attachments LIKE '%cdn.%'";
            assert_eq!(count(&state, urls).await, 0);
        }

        #[tokio::test]
        async fn only_the_move_post_writes() {
            let mut s = scene().await;
            let wizard = s.wizard().await;
            let api = wizard.api.clone();
            s.go(wizard).await.finished();
            assert!(s.mock.requests() > 30);
            assert_eq!(s.mock.non_gets(), 0, "a whole run reads and writes nothing");
            api.move_post(GENERAL, "We have moved.", false)
                .await
                .unwrap();
            assert_eq!(s.mock.non_gets(), 1);
            // Again: the same nonce, so no second post
            api.move_post(GENERAL, "We have moved.", false)
                .await
                .unwrap();
            assert_eq!(s.mock.posted().len(), 1);
        }

        #[tokio::test]
        async fn a_role_named_admin_hands_out_no_admin() {
            let mut s = scene().await;
            s.whole().await;
            let state = s.state.clone();
            // `frank` is called admin on Discord, and holds a role of that name
            let frank_row = format!(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders p \
                     JOIN acct_user_roles r ON r.user_id = p.account \
                     JOIN acct_roles g ON g.id = r.role_id \
                     WHERE p.dc_id = {FRANK} AND g.name = 'admin'"
            );
            assert_eq!(count(&state, &frank_row).await, 0);
            let admin = a_group(&state, "admin").await;
            assert_eq!(admin.scopes, ["*"], "the built-in group is what it was");
            let holders = "SELECT CAST(COUNT(*) AS BIGINT) FROM acct_user_roles r \
                               JOIN acct_roles g ON g.id = r.role_id WHERE g.name = 'admin'";
            assert_eq!(count(&state, holders).await, 1, "ann, and nobody it made");
            // The role's own group holds nothing at all, and what it could do waits
            let plain = a_group(&state, "admin-000101").await;
            assert!(plain.scopes.is_empty(), "{:?}", plain.scopes);
            let twin = a_group(&state, "admin-000101-power").await;
            assert!(
                !twin.scopes.iter().any(|p| p.contains('*')),
                "{:?}",
                twin.scopes
            );
            assert!(
                twin.scopes.contains(&"voipc:kick".to_string()),
                "{:?}",
                twin.scopes
            );
            let frank_waits = waiting(&mut s.ann).await;
            assert!(
                frank_waits.iter().any(|r| r.group == "admin-000101-power"),
                "{frank_waits:?}"
            );

            // Nobody can get anywhere signing in as them either
            let (mut c, _) = come(&state, &s.subject, FRANK, &["frankie"]).await.unwrap();
            settled(&mut c).await;
            let session = state
                .sessions
                .iter()
                .find(|m| m.username != "ann")
                .expect("they are on");
            // And `admin` is no name to have here: it would read as staff
            assert_ne!(session.username.to_lowercase(), "admin");
            let held = &session.account.as_ref().unwrap().scopes;
            assert!(held.is_empty(), "{held:?}");
            assert!(!session.can(Powers::KICK));
        }

        /// The plan's own test, through the driver: someone gets into the Discord account of
        /// a moderator, or an admin. They get the badge and the gates, and no power.
        #[tokio::test]
        async fn a_hijacked_placeholder_holds_no_power() {
            let mut s = scene().await;
            s.whole().await;
            let state = s.state.clone();
            assert!(
                waiting(&mut s.ann)
                    .await
                    .iter()
                    .any(|r| r.group == "moderators-power"),
                "the twin waits, and nobody has it"
            );
            let (mut c, _) = come(&state, &s.subject, DAN, &["dan_d"]).await.unwrap();
            settled(&mut c).await;
            let dan = account(&state, "dan_d").await;
            let sid = sid_of(&state, dan.id.0);
            let power_of = |state: &ServerState| {
                let session = state.sessions.get(&sid).unwrap();
                let a = session.account.as_ref().unwrap();
                (
                    a.scopes.clone(),
                    session.can(Powers::KICK),
                    session.is_moderator,
                )
            };
            let (scopes, can_kick, is_mod) = power_of(&state);
            assert!(scopes.is_empty() && !can_kick && !is_mod, "{scopes:?}");
            let held = groups_of(&state, "dan_d").await;
            assert!(!held.iter().any(|g| g.ends_with("-power")), "{held:?}");
            // The gates open, which is what they are for
            let staff = gate_of(&state, STAFF).await;
            assert!(state.passes(sid, &staff.groups));
            // Codes wake nothing, because there is nothing to wake
            totp_on(&mut c).await;
            settled(&mut c).await;
            let (scopes, can_kick, _) = power_of(&state);
            assert!(scopes.is_empty() && !can_kick, "{scopes:?}");
            // What they would try next: a kick, and a channel's gate
            let r = op(
                &mut c,
                AdminOp::Users {
                    search: String::new(),
                    offset: 0,
                },
                None,
            )
            .await;
            refusal_of(&r);

            // The control: the owner's OK, and only then
            let r = op(
                &mut s.ann,
                AdminOp::PowerAnswer {
                    id: dan.id.0,
                    group: "moderators-power".into(),
                    grant: true,
                },
                Some(code(&s.secret)),
            )
            .await;
            assert!(
                matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
                "{r:?}"
            );
            settled(&mut c).await;
            let (scopes, can_kick, _) = power_of(&state);
            assert!(!scopes.is_empty() && can_kick, "{scopes:?}");
            assert!(!scopes.iter().any(|p| p == "*"), "{scopes:?}");
        }

        /// The same thing run again: not a row, a name, a person or a group more.
        #[tokio::test]
        async fn a_rerun_with_nothing_new_changes_nothing() {
            let mut s = scene().await;
            s.whole().await;
            let state = s.state.clone();
            let rows = fingerprint(&state).await;
            assert!(rows.0 > 20, "{rows:?}");
            let cursor = s.cursor(LOUNGE).await;
            let accounts = "SELECT CAST(COUNT(*) AS BIGINT) FROM acct_users";
            let groups = "SELECT CAST(COUNT(*) AS BIGINT) FROM acct_roles";
            let made = (count(&state, accounts).await, count(&state, groups).await);
            let list = in_order(&state, "ann").await;
            let waits = waiting(&mut s.ann).await.len();
            let asked = s.mock.requests();

            let ran = s.whole().await;
            assert!(ran.emotes.is_empty(), "{:?}", ran.emotes);
            assert_eq!(fingerprint(&state).await, rows);
            assert_eq!(s.cursor(LOUNGE).await, cursor);
            assert_eq!(
                (count(&state, accounts).await, count(&state, groups).await),
                made
            );
            assert_eq!(in_order(&state, "ann").await, list);
            assert_eq!(waiting(&mut s.ann).await.len(), waits);
            let counts = &ran.out.report.counts;
            assert!(!counts.contains_key("messages"), "{counts:?}");
            assert!(!counts.contains_key("channels"), "{counts:?}");
            assert!(!counts.contains_key("accounts_made"), "{counts:?}");
            let q = format!(
                "SELECT CAST(archive_rows AS BIGINT) FROM voipc_imports WHERE id = {}",
                ran.run
            );
            assert_eq!(count(&state, &q).await, 0);
            // A channel at its cursor costs no request
            let walked = s.mock.asked().split_off(asked as usize);
            let lounge = format!("/channels/{LOUNGE}/messages?limit=100&after=");
            let lounge: Vec<_> = walked.iter().filter(|p| p.starts_with(&lounge)).collect();
            assert!(lounge.is_empty(), "{lounge:?}");
        }

        /// A cut in the middle of a channel. It begins again with the same run, and no copy.
        #[tokio::test]
        async fn resume() {
            // What it comes to with no cut: on a relay of its own
            let mut whole = scene().await;
            whole.mock.add_messages(LOUNGE, 250, 10);
            whole.whole().await;
            let want = fingerprint(&whole.state).await;
            assert!(want.0 > 250);

            let mut s = scene().await;
            s.mock.add_messages(LOUNGE, 250, 10);
            let state = s.state.clone();
            let wizard = s.wizard().await;
            let chosen = wizard.choices.clone();
            let run = s.begin(&wizard).await;
            let mut lounge_frames = 0;
            let mut link = Link::new(&mut s.ann);
            link.cut = Some(Box::new(move |step| {
                let is_lounge = matches!(
                    step,
                    AdminOp::ImportMessages {
                        channel: LOUNGE,
                        thread: None,
                        ..
                    }
                );
                lounge_frames += u32::from(is_lounge);
                lounge_frames == 3
            }));
            let ran = drive(&mut link, wizard, run, Duration::ZERO).await;
            assert_eq!(ran.out.stopped.as_deref(), Some("The connection was cut."));
            let cut_at = rows_of(&state, LOUNGE).await;
            assert!(cut_at > 0, "it got somewhere");
            let in_lounge = whole_lounge(&whole.state).await;
            assert!(
                cut_at < in_lounge,
                "and not to the end: {cut_at} of {in_lounge}"
            );
            let before_cursor = s.cursor(LOUNGE).await.unwrap();
            assert!(before_cursor > 1 && before_cursor < u64::MAX);
            let unfinished =
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports WHERE finished_at IS NULL";
            assert_eq!(
                count(&state, unfinished).await,
                1,
                "nothing says it is done"
            );

            // The connection is gone. The next session has to prove itself: a code again.
            // Another admin here, since a code cannot be used twice in one 30 seconds
            let sid = sid_of(&state, account(&state, "ann").await.id.0);
            let (zed, _, secret) = admin_account(&state, "zed").await;
            let Scene {
                db,
                subject,
                ann,
                mock,
                ..
            } = s;
            drop(ann);
            for _ in 0..200 {
                if !state.sessions.contains_key(&sid) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(!state.sessions.contains_key(&sid), "the connection ended");
            no_rate_limit(&state);
            let mut s = Scene {
                state: state.clone(),
                db,
                subject,
                ann: zed,
                secret,
                mock,
            };
            // The app is still open, so the page holds what was chosen. A restart cannot
            // tell "off" from "not reached", and says so: tick the ones wanted
            let mut wizard = s.wizard().await;
            let unreached = chosen
                .messages_on
                .difference(&wizard.choices.messages_on)
                .count();
            assert!(unreached > 0, "the cut was early enough to show it");
            wizard.choices = chosen;
            let step = AdminOp::ImportBegin {
                guild_id: G.to_string(),
                options: wizard.choices.options.clone(),
                backup_taken: false,
            };
            let r = op(&mut s.ann, step.clone(), None).await;
            assert!(
                matches!(r, AccountReply::Admin(AdminReply::StepUp)),
                "{r:?}"
            );
            let r = op(&mut s.ann, step, Some(code(&s.secret))).await;
            let AccountReply::Admin(AdminReply::ImportBegun {
                run: again,
                resumed: true,
                backup,
            }) = r
            else {
                panic!("not resumed: {r:?}")
            };
            assert_eq!(again, run, "the same run");
            let copy = format!("{}.before-import-{run}", s.db.0.display());
            assert_eq!(backup.as_deref(), Some(copy.as_str()));
            let second = format!("{}.before-import-{}", s.db.0.display(), run + 1);
            assert!(!std::path::Path::new(&second).exists(), "no second copy");

            let mut link = Link::new(&mut s.ann);
            drive(&mut link, wizard, run, Duration::ZERO)
                .await
                .finished();
            assert_eq!(fingerprint(&state).await, want, "each row once, and all");
            let after = s.cursor(LOUNGE).await.unwrap();
            assert!(after > before_cursor, "it only rises");
            assert_eq!(rows_of(&state, LOUNGE).await, in_lounge);
            let runs = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports";
            assert_eq!(count(&state, runs).await, 1, "no second run");
            assert_eq!(count(&state, unfinished).await, 0);
        }

        async fn whole_lounge(state: &ServerState) -> i64 {
            rows_of(state, LOUNGE).await
        }

        #[tokio::test]
        async fn delta() {
            let mut s = scene().await;
            s.whole().await;
            let state = s.state.clone();
            let rows = rows_here(&state).await;
            let (lounge_rows, cursor) = (
                rows_of(&state, LOUNGE).await,
                s.cursor(LOUNGE).await.unwrap(),
            );

            // What the operator fixed by hand: a name, and a gate
            let id = live(&state, GENERAL).await.unwrap().0;
            let by_hand = ChannelGate {
                groups: vec!["moderators".into()],
                speakers: vec![],
            };
            let step = save_op(Some(id), "town-square", true, Some(by_hand.clone()));
            saved(&op(&mut s.ann, step, Some(code(&s.secret))).await);
            let before = waiting(&mut s.ann).await.len();

            s.mock.use_v2();
            let wizard = s.wizard().await;
            assert!(wizard.choices.messages_on.contains(&NEW_ROOM), "new, so on");
            assert!(
                !wizard.choices.messages_on.contains(&NEW_HIDEOUT),
                "private, so off"
            );
            let ran = s.go(wizard).await.finished();

            // Only what is new: one channel walked, one role, ten messages
            assert_eq!(rows_of(&state, NEW_ROOM).await, 2);
            assert_eq!(rows_of(&state, LOUNGE).await, lounge_rows + 8);
            assert_eq!(rows_here(&state).await, rows + 10);
            assert_eq!(
                ran.out.report.counts["messages"], 10,
                "{:?}",
                ran.out.report.counts
            );
            assert_eq!(
                ran.out.report.counts["channels"], 2,
                "{:?}",
                ran.out.report.counts
            );
            assert!(s.cursor(LOUNGE).await.unwrap() > cursor);
            let old_row = row_at(&state, LOUNGE as i64, 0, M + 5001).await.unwrap();
            assert_ne!(
                old_row.import_id, ran.run,
                "an old row keeps the run that brought it"
            );
            let new_group = a_group(&state, NEW_ROLE).await;
            assert!(new_group.scopes.is_empty());
            assert_eq!(
                waiting(&mut s.ann).await.len(),
                before + 1,
                "a new role's twin waits for the one holding it"
            );

            // What the operator fixed stays fixed
            let general = live(&state, GENERAL).await.unwrap();
            assert_eq!(general.1.name, "town-square");
            assert_eq!(general.2, by_hand);
            // The report says what a delta is
            assert!(ran.out.report.kept().contains("New messages only"));
            // Older messages stay as first read, though Discord's own rows are asked no more
            let lounge = format!("/channels/{LOUNGE}/messages?limit=100&after={cursor}");
            assert!(s.mock.asked().contains(&lounge), "from the cursor");
            let from_0 = format!("/channels/{LOUNGE}/messages?limit=100&after=0");
            let asked = s.mock.asked();
            assert_eq!(
                asked.iter().filter(|p| **p == from_0).count(),
                1,
                "the first run's only"
            );
        }

        /// A channel left out has no row, and a channel with its messages off has no cursor.
        /// What the next run chose must follow from that, or it fails open.
        #[tokio::test]
        async fn a_delta_remembers_what_was_left_out_and_what_was_off() {
            let mut s = scene().await;
            let mut wizard = s.wizard().await;
            wizard.choices.left_out.insert(NEWS);
            wizard.choices.messages_on.remove(&LOUNGE);
            s.go(wizard).await.finished();
            let state = s.state.clone();
            assert!(live(&state, NEWS).await.is_none());
            assert_eq!(rows_of(&state, LOUNGE).await, 0);
            assert_eq!(s.cursor(LOUNGE).await, Some(0));

            s.mock.use_v2();
            let wizard = s.wizard().await;
            assert!(wizard.choices.left_out.contains(&NEWS), "still out");
            assert!(!wizard.choices.messages_on.contains(&LOUNGE), "still off");
            // The controls: one that came stays on, and one made since comes
            assert!(wizard.choices.messages_on.contains(&GENERAL));
            assert!(!wizard.choices.left_out.contains(&NEW_ROOM));
            assert!(wizard.choices.messages_on.contains(&NEW_ROOM));
            s.go(wizard).await.finished();
            assert!(live(&state, NEWS).await.is_none());
            assert_eq!(rows_of(&state, LOUNGE).await, 0);
            assert_eq!(s.cursor(LOUNGE).await, Some(0));
            assert_eq!(rows_of(&state, NEW_ROOM).await, 2);
        }

        /// Never `MAX(dc_id)` as a cursor: what a member took away would come back.
        #[tokio::test]
        async fn a_deleted_top_row_does_not_come_back() {
            let mut s = scene().await;
            s.whole().await;
            let state = s.state.clone();
            let (id, ..) = live(&state, LOUNGE).await.unwrap();
            let target = ArchiveTarget::Message {
                channel_id: id,
                id: LOUNGE_TOP.to_string(),
            };
            let r = op(
                &mut s.ann,
                AdminOp::ArchiveDelete { target },
                Some(code(&s.secret)),
            )
            .await;
            assert!(
                matches!(r, AccountReply::Admin(AdminReply::ArchiveDeleted { .. })),
                "{r:?}"
            );
            tidied(&state).await;
            assert!(row_at(&state, LOUNGE as i64, 0, LOUNGE_TOP).await.is_none());
            // So the highest id held is below the cursor: the walk must go by the cursor
            let high = format!(
                "SELECT CAST(MAX(dc_id) AS BIGINT) FROM voipc_archive WHERE channel = {LOUNGE} AND thread = 0"
            );
            assert!(count(&state, &high).await < LOUNGE_TOP);
            assert_eq!(s.cursor(LOUNGE).await, Some(LOUNGE_TOP as u64));

            let asked = s.mock.requests();
            s.mock.use_v2();
            s.whole().await;
            assert!(row_at(&state, LOUNGE as i64, 0, LOUNGE_TOP).await.is_none());
            // It was not even asked for, and the control: what is new came
            let walked = s.mock.asked().split_off(asked as usize);
            let below = format!(
                "/channels/{LOUNGE}/messages?limit=100&after={}",
                LOUNGE_TOP - 1
            );
            assert!(!walked.contains(&below), "{walked:?}");
            assert!(rows_of(&state, LOUNGE).await > 0);

            // Should the same row reach the relay some other way, it is still out
            let run = {
                let wizard = s.wizard().await;
                s.begin(&wizard).await
            };
            let row = a_row(LOUNGE_TOP as u64, DAN, "back again");
            let (stored, skipped) =
                acked(&mut s.ann, run, LOUNGE, None, LOUNGE_TOP as u64, vec![row]).await;
            assert_eq!((stored, skipped), (0, 1));
            assert!(row_at(&state, LOUNGE as i64, 0, LOUNGE_TOP).await.is_none());
        }

        /// G1: the notice promises this before the first run, so it has to work there.
        #[tokio::test]
        async fn an_id_left_out_before_the_first_run_gets_no_account_and_no_rows() {
            let mut s = scene().await;
            let state = s.state.clone();
            let step = AdminOp::MoveExclude {
                dc_id: DAN.to_string(),
                on: true,
                erase: true,
            };
            let r = op(&mut s.ann, step, Some(code(&s.secret))).await;
            assert_eq!(excluded_ids(&r).len(), 1);
            s.whole().await;

            assert!(!placeholder_of(&state, DAN).await);
            assert_eq!(rows_by(&state, DAN).await, 0);
            // Nor by name, in what someone else wrote of them
            assert!(row_at(&state, LOUNGE as i64, 0, M + 5001).await.is_none());
            let said_by_eva = row_at(&state, LOUNGE as i64, 0, M + 5002).await.unwrap();
            assert!(
                said_by_eva.body.contains("@unknown"),
                "{}",
                said_by_eva.body
            );
            assert!(!said_by_eva.body.contains("dan"), "{}", said_by_eva.body);
            // The control: their neighbour came whole
            assert!(placeholder_of(&state, EVA).await);
            assert!(rows_by(&state, EVA).await > 0);
            assert!(rows_here(&state).await > 10);
        }

        #[tokio::test]
        async fn someone_held_has_no_account_and_their_posts_still_come() {
            let mut s = scene().await;
            let state = s.state.clone();
            let step = AdminOp::MoveExclude {
                dc_id: BEA.to_string(),
                on: true,
                erase: false,
            };
            op(&mut s.ann, step, Some(code(&s.secret))).await;
            s.whole().await;
            assert!(!placeholder_of(&state, BEA).await);
            assert!(rows_by(&state, BEA).await > 0, "held is not erased");
            assert!(placeholder_of(&state, EVA).await, "the control");
        }

        /// Leaving someone out after a run takes what came of them, through the worker, and
        /// the next run does not bring it back.
        #[tokio::test]
        async fn exclude_after_a_run_takes_their_rows_for_good() {
            let mut s = scene().await;
            s.whole().await;
            let state = s.state.clone();
            assert!(rows_by(&state, DAN).await > 0);
            let step = AdminOp::MoveExclude {
                dc_id: DAN.to_string(),
                on: true,
                erase: true,
            };
            let r = op(&mut s.ann, step, Some(code(&s.secret))).await;
            assert_eq!(excluded_ids(&r).len(), 1);
            tidied(&state).await;
            assert_eq!(rows_by(&state, DAN).await, 0);
            assert!(!placeholder_of(&state, DAN).await);
            s.mock.use_v2();
            s.whole().await;
            assert_eq!(rows_by(&state, DAN).await, 0);
            assert!(!placeholder_of(&state, DAN).await);
            assert!(rows_by(&state, EVA).await > 0, "the control");
        }

        #[tokio::test]
        async fn anonymise_removes_id_and_name_before_it_leaves_the_machine() {
            let mut s = scene().await;
            s.whole().await;
            let state = s.state.clone();
            let former = (None, "Former member");
            let zed = row_at(&state, LOUNGE as i64, 0, M + 5009).await.unwrap();
            assert_eq!(name_of_row(&zed), former);
            let gone = row_at(&state, LOUNGE as i64, 0, M + 5010).await.unwrap();
            assert_eq!(name_of_row(&gone), former);
            assert_eq!(rows_by(&state, ZED).await, 0);
            assert_eq!(rows_by(&state, DELETED_USER).await, 0);
            // A mention does not name them either, in what a member wrote
            let top = row_at(&state, LOUNGE as i64, 0, LOUNGE_TOP).await.unwrap();
            assert!(!top.body.contains("zed"), "{}", top.body);
            assert!(top.body.contains("Former member"), "{}", top.body);
            // The controls: a member's row and a webhook's are what they were
            let dan = row_at(&state, LOUNGE as i64, 0, M + 5001).await.unwrap();
            assert_eq!(dan.author, Some(DAN as i64));
            let hook = row_at(&state, LOUNGE as i64, 0, M + 5008).await.unwrap();
            assert_eq!(name_of_row(&hook), (None, "Deploy bot"));
            // Nobody's name reaches anything else
            let names = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive \
                             WHERE author_name = 'Zed Z' OR body LIKE '%Zed Z%'";
            assert_eq!(count(&state, names).await, 0);
        }

        #[tokio::test]
        async fn anonymise_off_keeps_them() {
            let mut s = scene().await;
            let mut wizard = s.wizard().await;
            wizard.choices.options.anonymise = false;
            s.go(wizard).await.finished();
            let state = s.state.clone();
            let zed = row_at(&state, LOUNGE as i64, 0, M + 5009).await.unwrap();
            assert_eq!(name_of_row(&zed), (Some(ZED as i64), "Zed Z"));
            assert_eq!(rows_by(&state, DELETED_USER).await, 1);
        }

        #[tokio::test]
        async fn no_messages_brings_the_channels_and_nothing_anyone_wrote() {
            let mut s = scene().await;
            let mut wizard = s.wizard().await;
            wizard.choices.options.messages = false;
            wizard.choices.options.acknowledged = false;
            s.go(wizard).await.finished();
            let state = s.state.clone();
            assert!(live(&state, LOUNGE).await.is_some());
            assert_eq!(rows_here(&state).await, 0);
            assert_eq!(s.cursor(LOUNGE).await, Some(0));
            assert_eq!(s.cursor(LOUNGE_THREAD as u64).await, None);
            let walked = s.mock.asked();
            let last_read = walked
                .iter()
                .rposition(|p| p.contains("/threads/archived"))
                .unwrap();
            assert!(
                !walked[last_read + 1..]
                    .iter()
                    .any(|p| p.contains("/messages?limit=100&after=")),
                "not a page was read"
            );
            // The next run keeps it that way, with no new data anywhere
            let wizard = s.wizard().await;
            assert!(!wizard.choices.options.messages);
            assert!(!wizard.choices.messages_on.contains(&LOUNGE));
        }

        /// The owner's rule: a private channel's history needs its tick. Its name and gate
        /// come anyway, which the tick screen says, and its threads do not.
        #[tokio::test]
        async fn private_channel_history_needs_the_tick() {
            let mut s = scene().await;
            let wizard = s.wizard().await;
            assert!(!wizard.choices.messages_on.contains(&STAFF));
            assert!(!wizard.choices.messages_on.contains(&VAULT));
            s.go(wizard).await.finished();
            let state = s.state.clone();
            assert!(
                live(&state, STAFF).await.is_some(),
                "the channel comes, gated"
            );
            assert_eq!(rows_of(&state, STAFF).await, 0);
            assert_eq!(rows_of(&state, VAULT).await, 0);
            assert_eq!(s.cursor(STAFF).await, Some(0));
            assert_eq!(s.cursor(STAFF_THREAD as u64).await, None);
            assert!(
                row_at(&state, STAFF as i64, 0, STAFF_THREAD)
                    .await
                    .is_none(),
                "a thread's name is what the tick is for, as much as its messages"
            );
            let staff_page = format!("/channels/{STAFF}/messages?limit=100&after=");
            let thread_page = format!("/channels/{STAFF_THREAD}/messages?limit=100&after=");
            assert!(!s.mock.asked().iter().any(|p| p.starts_with(&staff_page)));
            assert!(!s.mock.asked().iter().any(|p| p.starts_with(&thread_page)));

            // The control: ticked, on a relay of its own, all of it comes
            let mut s = scene().await;
            let mut wizard = s.wizard().await;
            wizard.choices.messages_on.insert(STAFF);
            s.go(wizard).await.finished();
            let state = s.state.clone();
            assert_eq!(
                rows_of(&state, VAULT).await,
                0,
                "another's tick says nothing of it"
            );
            assert!(rows_of(&state, STAFF).await >= 3);
            let root = row_at(&state, STAFF as i64, 0, STAFF_THREAD).await.unwrap();
            assert_eq!(root.thread_name.as_deref(), Some("the rota"));
        }

        /// C9: a channel someone deleted by hand must not stop every later delta.
        #[tokio::test]
        async fn a_channel_removed_by_hand_is_said_and_stops_nothing() {
            let mut s = scene().await;
            s.whole().await;
            let state = s.state.clone();
            let (id, ..) = live(&state, GENERAL).await.unwrap();
            let step = AdminOp::ChannelDelete { id };
            let r = op(&mut s.ann, step, Some(code(&s.secret))).await;
            assert!(matches!(r, AccountReply::Admin(_)), "{r:?}");
            tidied(&state).await;
            assert_eq!(rows_of(&state, GENERAL).await, 0);

            s.mock.use_v2();
            let ran = s.whole().await;
            assert!(live(&state, GENERAL).await.is_none(), "it stays removed");
            assert_eq!(rows_of(&state, GENERAL).await, 0);
            let text = ran.out.report.end_screen().join("\n");
            assert!(text.contains("#general"), "{text}");
            assert_eq!(ran.out.report.counts["channels"], 2, "the new ones");
            assert!(
                !ran.out.report.kept().contains("#general:"),
                "{}",
                ran.out.report.kept()
            );
            // The control: everything else went on
            assert_eq!(rows_of(&state, NEW_ROOM).await, 2);
        }

        /// A gate opened by hand between runs: what was private must not land where everyone
        /// can read it. The channel is skipped, and the run goes on.
        /// A delta's wizard, once Discord has closed `#lounge` after the first run: `@everyone`
        /// loses it. Its tick starts off, and the operator gives it: what is looked at here is
        /// the relay's refusal.
        async fn closed_since(s: &mut Scene) -> Wizard {
            s.mock.add_messages(LOUNGE, 3, 8);
            s.mock.deny_everyone(LOUNGE, discord::VIEW_CHANNEL);
            let mut wizard = s.wizard().await;
            assert!(
                !wizard.choices.messages_on.contains(&LOUNGE),
                "a private channel starts off, whatever the relay says of it"
            );
            wizard.choices.messages_on.insert(LOUNGE);
            wizard
        }

        /// Public at the first run, closed on Discord since, open here: not a row.
        #[tokio::test]
        async fn a_channel_closed_on_discord_since_takes_no_rows_until_it_has_a_gate() {
            let mut s = scene().await;
            s.whole().await;
            let state = s.state.clone();
            let rows = rows_of(&state, LOUNGE).await;
            let cursor = s.cursor(LOUNGE).await;
            let thread = s.cursor(LOUNGE_THREAD as u64).await;
            let wizard = closed_since(&mut s).await;
            let ran = s.go(wizard).await.finished();
            assert_eq!(rows_of(&state, LOUNGE).await, rows, "not one more");
            assert_eq!(
                s.cursor(LOUNGE).await,
                cursor,
                "and the next run takes them"
            );
            assert_eq!(s.cursor(LOUNGE_THREAD as u64).await, thread);
            let text = ran.out.report.end_screen().join("\n");
            assert!(text.contains("#lounge: Private on Discord now"), "{text}");

            // The gate it asks for, set by hand: the same delta files them there
            let (id, ..) = live(&state, LOUNGE).await.unwrap();
            let gate = ChannelGate {
                groups: strings(&["regulars"]),
                speakers: vec![],
            };
            let step = AdminOp::GateSet {
                channel_id: id,
                gate,
            };
            let r = op(&mut s.ann, step, Some(code(&s.secret))).await;
            assert!(
                matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
                "{r:?}"
            );
            let mut wizard = s.wizard().await;
            wizard.choices.messages_on.insert(LOUNGE);
            let ran = s.go(wizard).await.finished();
            assert_eq!(rows_of(&state, LOUNGE).await, rows + 3, "the control");
            let text = ran.out.report.end_screen().join("\n");
            assert!(!text.contains("#lounge: Private"), "{text}");
            assert_eq!(gate_of(&state, LOUNGE).await.groups, ["regulars"]);
        }

        /// A dry-run kept since before it closed: the run asks, and the relay refuses the row.
        #[tokio::test]
        async fn a_channel_closed_after_the_dry_run_takes_no_rows() {
            let mut s = scene().await;
            s.whole().await;
            let state = s.state.clone();
            let rows = rows_of(&state, LOUNGE).await;
            s.mock.add_messages(LOUNGE, 3, 8);
            let wizard = s.wizard().await;
            s.mock.deny_everyone(LOUNGE, discord::VIEW_CHANNEL);
            let ran = s.go(wizard).await.finished();
            assert_eq!(rows_of(&state, LOUNGE).await, rows, "not one more");
            let text = ran.out.report.end_screen().join("\n");
            assert!(text.contains("#lounge: Private on Discord now"), "{text}");
            // The control: open again, and a dry-run's choices take them
            s.mock.deny_everyone(LOUNGE, 0);
            let wizard = s.wizard().await;
            s.go(wizard).await.finished();
            assert_eq!(rows_of(&state, LOUNGE).await, rows + 3);
        }

        /// With Channels off nothing asks the relay about the row, and none is needed: messages
        /// need channels (`plan::effective`), so such a run walks nothing at all.
        #[tokio::test]
        async fn with_channels_off_a_channel_closed_since_takes_no_rows_either() {
            let mut s = scene().await;
            s.whole().await;
            let state = s.state.clone();
            let rows = fingerprint(&state).await;
            let in_lounge = rows_of(&state, LOUNGE).await;
            let cursor = s.cursor(LOUNGE).await;
            let mut wizard = closed_since(&mut s).await;
            wizard.choices.options.channels = false;
            assert!(wizard.choices.options.messages, "as the operator left it");
            s.go(wizard).await.finished();
            assert_eq!(fingerprint(&state).await, rows, "not one more");
            assert_eq!(s.cursor(LOUNGE).await, cursor);
            // The control: Channels on, and open on Discord after all
            s.mock.deny_everyone(LOUNGE, 0);
            let mut wizard = s.wizard().await;
            wizard.choices.options.channels = true;
            s.go(wizard).await.finished();
            assert_eq!(rows_of(&state, LOUNGE).await, in_lounge + 3);
        }

        /// What a real relay says of a private channel ticked last time is a cursor, and that
        /// is not a tick. Forgotten, it falls behind and loses nothing.
        #[tokio::test]
        async fn a_private_channel_ticked_last_time_takes_its_tick_again() {
            let mut s = scene().await;
            let mut wizard = s.wizard().await;
            wizard.choices.messages_on.insert(STAFF);
            s.go(wizard).await.finished();
            let state = s.state.clone();
            let rows = rows_of(&state, STAFF).await;
            assert!(rows > 0);
            s.mock.add_messages(STAFF, 3, 8);
            let wizard = s.wizard().await;
            assert!(!wizard.choices.messages_on.contains(&STAFF));
            s.go(wizard).await.finished();
            assert_eq!(rows_of(&state, STAFF).await, rows, "not without the tick");
            // The control: ticked, the next run catches up
            let mut wizard = s.wizard().await;
            wizard.choices.messages_on.insert(STAFF);
            s.go(wizard).await.finished();
            assert_eq!(rows_of(&state, STAFF).await, rows + 3);
        }

        #[tokio::test]
        async fn a_private_channel_opened_since_takes_no_rows_and_stops_nothing() {
            let mut s = scene().await;
            let mut wizard = s.wizard().await;
            wizard.choices.messages_on.insert(STAFF);
            s.go(wizard).await.finished();
            let state = s.state.clone();
            let rows = rows_of(&state, STAFF).await;
            // What a `*` may do, and the only way to get here
            let (id, ..) = live(&state, STAFF).await.unwrap();
            let open = ChannelGate::default();
            saved(
                &op(
                    &mut s.ann,
                    save_op(Some(id), "staff", true, Some(open)),
                    Some(code(&s.secret)),
                )
                .await,
            );
            // Something new in it, so that the run has something to file
            s.mock.script(Scripted::new(
                &format!("/channels/{STAFF}/messages?limit=100&after={}", M + 7002),
                1,
                200,
                &[],
                &format!(
                    r#"[{{"id":"{}","type":0,"author":{{"id":"{DAN}","username":"dan_d"}},"content":"new"}}]"#,
                    M + 7003
                ),
            ));
            let mut wizard = s.wizard().await;
            wizard.choices.messages_on.insert(STAFF);
            wizard
                .read
                .channels
                .iter_mut()
                .find(|c| c.id == STAFF)
                .unwrap()
                .last_message_id = Some(M as u64 + 7003);
            let ran = s.go(wizard).await.finished();
            assert_eq!(rows_of(&state, STAFF).await, rows, "not a row more");
            let text = ran.out.report.end_screen().join("\n");
            assert!(text.contains("#staff: Private on Discord now"), "{text}");
            assert!(ran.out.report.kept().contains("counts"));
        }

        #[tokio::test]
        async fn the_kept_report_names_nothing_left_out_and_nobody() {
            let mut s = scene().await;
            let mut wizard = s.wizard().await;
            wizard.choices.left_out.insert(VAULT);
            let ran = s.go(wizard).await.finished();
            let stored = stored_report(&mut s.ann, ran.run).await;
            assert_eq!(stored, ran.out.report.kept());
            assert!(!stored.contains("vault"), "{stored}");
            assert!(!stored.contains("eva"), "{stored}");
            assert!(!stored.contains(&EVA.to_string()), "{stored}");
            let said: serde_json::Value = serde_json::from_str(&stored).unwrap();
            assert!(said["counts"]["messages"].as_u64().unwrap() > 0);
            // The control: the screen does say who a rule named
            let screen = ran.out.report.end_screen().join("\n");
            assert!(screen.contains(&EVA.to_string()), "{screen}");
        }

        /// `undo` of what a real run made, newest first: channels, categories, emotes and
        /// rows go, and whoever came stays. Then it can all be done over.
        #[tokio::test]
        async fn undo() {
            let mut s = scene().await;
            let first = s.whole().await;
            let state = s.state.clone();
            let accounts = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders";
            let want = fingerprint(&state).await;
            let (_dan, _) = come(&state, &s.subject, DAN, &["dan_d"]).await.unwrap();
            s.mock.use_v2();
            let second = s.whole().await;
            assert!(rows_here(&state).await > want.0);

            // The older waits for the newer
            let r = op(
                &mut s.ann,
                AdminOp::ImportUndo { run: first.run },
                Some(code(&s.secret)),
            )
            .await;
            assert!(refusal_of(&r).contains("later run"), "{r:?}");

            // A delta's undo leaves what the run before it made
            undo_all(&mut s.ann, second.run).await;
            tidied(&state).await;
            assert!(live(&state, NEW_ROOM).await.is_none());
            assert!(live(&state, LOUNGE).await.is_some());
            assert_eq!(fingerprint(&state).await, want);
            assert_eq!(
                s.cursor(LOUNGE).await,
                Some(LOUNGE_TOP as u64),
                "it falls back"
            );

            undo_all(&mut s.ann, first.run).await;
            tidied(&state).await;
            for gone in [GENERAL, LOUNGE, STAFF, FORUM] {
                assert!(live(&state, gone).await.is_none(), "{gone}");
            }
            assert_eq!(rows_here(&state).await, 0);
            let cats = state.layout.read().await.categories.len();
            assert_eq!(cats, 0);
            let items = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_items";
            assert_eq!(count(&state, items).await, 0);
            let cursors = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_cursors";
            assert_eq!(count(&state, cursors).await, 0);
            // Who came stays, without those groups; who did not is gone
            account(&state, "dan_d").await;
            let held = groups_of(&state, "dan_d").await;
            assert!(!held.contains(&"moderators".to_string()), "{held:?}");
            assert!(relay_of(&state)
                .store()
                .user_by_username("eva_e")
                .await
                .unwrap()
                .is_none());
            // The mark that they opened it stays, and only that
            assert_eq!(count(&state, accounts).await, 1);
            // And nothing of that is in the way of doing it again
            let again = s.whole().await;
            assert_eq!(rows_of(&state, NEW_ROOM).await, 2);
            assert!(live(&state, LOUNGE).await.is_some());
            assert_eq!(
                s.cursor(LOUNGE).await.map(|h| h > LOUNGE_TOP as u64),
                Some(true)
            );
            assert!(again.out.report.counts["messages"] > 10);
        }

        /// With no help from the test: the relay's own rate limit, at the driver's own pace,
        /// and then far past that pace. Nothing is lost either way.
        #[tokio::test]
        async fn the_relays_own_rate_limit_slows_a_run_and_loses_nothing() {
            let mut whole = scene().await;
            whole.whole().await;
            let want = fingerprint(&whole.state).await;

            // As fast as it can go: told to slow down, and it does
            let mut s = at_the_relays_own_rate().await;
            let state = s.state.clone();
            let wizard = s.wizard().await;
            let run = s.begin(&wizard).await;
            // Very little left in the bucket, so the limit is reached at once
            for mut session in state.sessions.iter_mut() {
                session.account_rate = voipc_relay_rate::RateLimiter::new(3.0, 30.0);
            }
            let mut link = Link::new(&mut s.ann);
            let ran = drive(&mut link, wizard, run, Duration::ZERO).await;
            assert_eq!(ran.out.stopped, None);
            assert!(link.told_to_slow_down > 0, "it never reached the limit");
            assert_eq!(fingerprint(&state).await, want);

            // At its own pace, and under the relay's real limit: it is not told once
            let mut s = at_the_relays_own_rate().await;
            let state = s.state.clone();
            let wizard = s.wizard().await;
            let run = s.begin(&wizard).await;
            let mut link = Link::new(&mut s.ann);
            let ran = drive(&mut link, wizard, run, run::FRAME_PACE).await;
            assert_eq!(ran.out.stopped, None);
            assert_eq!(link.told_to_slow_down, 0);
            assert_eq!(fingerprint(&state).await, want);
        }

        /// `voipc-import` holds a copy of the rule, because this crate is a binary and cannot
        /// be depended on. A name it passes must be one the relay passes.
        #[test]
        fn the_importers_name_rule_is_the_relays() {
            let mut bad = 0;
            for c in (0..=u32::from(char::MAX)).filter_map(char::from_u32) {
                assert_eq!(
                    voipc_import::names::bad_name_char(c),
                    crate::session::bad_name_char(c),
                    "U+{:04X}",
                    u32::from(c)
                );
                bad += u32::from(crate::session::bad_name_char(c));
            }
            assert!(bad > 50, "only {bad}");
        }

        /// Someone banned on Discord cannot open what the run made for them.
        #[tokio::test]
        async fn someone_banned_on_discord_cannot_open_what_the_run_made() {
            let mut s = scene().await;
            s.whole().await;
            let state = s.state.clone();
            assert!(placeholder_of(&state, BANNED).await);
            let out = come(&state, &s.subject, BANNED, &["banned-one"]).await;
            assert!(out.is_err(), "they got in");
            // The control: someone who is not banned does
            come(&state, &s.subject, EVA, &["eva-e"]).await.unwrap();
        }

        /// A category holding only what was left out: its name would say what was hidden.
        #[tokio::test]
        async fn a_category_with_nothing_in_it_stays_home() {
            let mut s = scene().await;
            let mut wizard = s.wizard().await;
            wizard.choices.left_out = wizard
                .read
                .channels
                .iter()
                .filter(|c| c.parent_id == Some(TALK))
                .map(|c| c.id)
                .collect();
            s.go(wizard).await.finished();
            let names: Vec<String> = s
                .state
                .layout
                .read()
                .await
                .categories
                .iter()
                .map(|c| c.name.clone())
                .collect();
            assert_eq!(names, ["Voice rooms", "Help"]);
        }
    }

    /// An accounts database as 1.11.0 left it (tests/fixtures/1.11.0, written once by
    /// 1.11's own code, see its README): a start on it opens and migrates it, every
    /// table migrations 0006 to 0010 made keeps its rows, bob signs in with his
    /// password and still reads the DM alice kept for him, and the lounge still
    /// serves him alice's kept post with his seat and the chain's seal.
    #[tokio::test]
    async fn a_1_11_accounts_database_opens_signs_in_and_keeps_everything() {
        use voipc_crypto::log::{open_entry, unwrap, LogKey, ROW_BYTES};
        use voipc_protocol::messages::ChainAsk;
        async fn next(c: &mut Client, r: AccountRequest) -> AccountReply {
            c.send(&ClientMessage::Account(r)).await;
            let m = c
                .expect("an answer", |m| {
                    matches!(m, ServerMessage::Account(r) if !matches!(
                        r,
                        AccountReply::LogNews { .. } | AccountReply::LogPending { .. } | AccountReply::Info(_)
                    ))
                })
                .await;
            let ServerMessage::Account(r) = m else {
                unreachable!()
            };
            r
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/1.11.0");
        let meta: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("accounts.json")).unwrap())
                .unwrap();
        let db = TempDb(std::env::temp_dir().join(format!(
            "voipc-upgrade-{}.db",
            hex::encode(rand::random::<[u8; 8]>())
        )));
        std::fs::copy(dir.join("voipc.db"), &db.0).unwrap();
        let state = super::super::layouts::restart(&db, Vec::new()).await;
        assert_eq!(hex::encode(relay_of(&state).relay_id), meta["relay_id"]);
        for t in FIXTURE_1_11_TABLES {
            let n = count(&state, &format!("SELECT CAST(COUNT(*) AS BIGINT) FROM {t}")).await;
            assert_eq!(Some(n), meta["tables"][t].as_i64(), "{t}");
        }

        // The DM, as in the 0.12 fixture
        let (mut bob, b, _) = sign_in_password(&state, "bob").await;
        assert_eq!(hex::encode(b.id), meta["bob"]);
        let conv = meta["conv"].as_str().unwrap().to_string();
        let AccountReply::Wraps { wraps, .. } =
            next(&mut bob, AccountRequest::WrapsFetch { conv: conv.clone() }).await
        else {
            panic!("no wraps")
        };
        let bob_lk =
            LogKey::from_bytes(&hex::decode(meta["bob_logkey"].as_str().unwrap()).unwrap())
                .unwrap();
        let key = unwrap(
            &bob_lk,
            &wraps[0].wrapped,
            &conv,
            &wraps[0].owner,
            wraps[0].epoch,
            &b.id,
        )
        .unwrap();
        let AccountReply::LogPage { entries, .. } = next(
            &mut bob,
            AccountRequest::LogFetch {
                conv: conv.clone(),
                after: 0,
            },
        )
        .await
        else {
            panic!("no page")
        };
        let alice_lk = hex::decode(meta["alice_logkey_public"].as_str().unwrap()).unwrap();
        let (envelope, _) = open_entry(
            &key,
            &conv,
            &entries[0].sender,
            entries[0].epoch,
            &alice_lk,
            &entries[0].ct,
        )
        .unwrap();
        assert_eq!(
            voipc_crypto::envelope::open_envelope(&envelope).text,
            meta["text"]
        );

        // The lounge, imported, with its log; alice's post and what opens it for bob
        let log = meta["log"].as_str().unwrap().to_string();
        let id = lounge(&state).await;
        assert_eq!(state.channels.read().await[&id].info.log, log);
        enter(&mut bob, id).await;
        let AccountReply::ChainPage { entries, .. } = next(
            &mut bob,
            AccountRequest::ChainFetch {
                conv: log.clone(),
                after: 0,
            },
        )
        .await
        else {
            panic!("no chain page")
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].ct, vec![0x55; 64]);
        let alice: [u8; 16] = hex::decode(meta["alice"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let ask = ChainAsk {
            owner: alice,
            chain: 1,
            from: None,
        };
        let AccountReply::WrapsPage { keys, .. } = next(
            &mut bob,
            AccountRequest::WrapsPage {
                conv: log.clone(),
                asks: vec![ask],
            },
        )
        .await
        else {
            panic!("no keys")
        };
        let seal = keys[0].seal.as_ref().expect("the chain's seal");
        assert_eq!((seal.bucket, seal.version, seal.index), (7, 0, 0));
        assert_eq!(seal.sealed, vec![0xC3; ROW_BYTES]);
        assert_eq!(keys[0].seat, Some((0, vec![0xB2; ROW_BYTES])));
    }
}
