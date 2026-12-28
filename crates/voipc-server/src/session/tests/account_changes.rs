//! An account that changes while something of its is under way: a sign-in waiting at its last
//! step, a reset waiting for its answer, a connection whose sign-in was ended elsewhere.

use super::*;
use voipc_crypto::account::{DeviceEnrol, DeviceKey, Method, SignIn, SignedIn, Step};

const HOME: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
/// l4f's kind for a device key.
const DEVKEY_KIND: &str = "devkey";

async fn asks(c: &mut Client, ask: AccountRequest) -> AccountReply {
    c.send(&ClientMessage::Account(ask)).await;
    match c.expect("an answer", |m| reply(m).is_some()).await {
        ServerMessage::Account(r) => r,
        _ => unreachable!(),
    }
}

/// Remembers `c`'s device: its key, or what the relay said.
async fn remember(c: &mut Client, signed: &SignedIn) -> Result<DeviceKey, String> {
    let (enrol, ask) = DeviceEnrol::start(signed.relay_id);
    c.send(&ask).await;
    for _ in 0..2 {
        match c.expect("an answer", |m| reply(m).is_some()).await {
            ServerMessage::Account(AccountReply::Error { reason, .. }) => return Err(reason),
            ServerMessage::Account(AccountReply::DeviceAdded) => break,
            ServerMessage::Account(r) => c.send(&enrol.on_reply(&r).unwrap()).await,
            _ => unreachable!(),
        }
    }
    Ok(DeviceKey::from_parts(enrol.key.device_id, enrol.key.pkcs8().to_vec()).unwrap())
}

async fn device_keys(state: &ServerState, id: [u8; 16]) -> usize {
    let store = state.accounts.as_ref().unwrap().store();
    let keys = store.credentials_of(AccountId(id), DEVKEY_KIND).await;
    keys.unwrap().len()
}

/// Whoever is put out from the server's shell has the connection until `revalidate` finds it:
/// what they write in those minutes must not let them back in, or keep the owner out.
#[tokio::test]
async fn a_connection_whose_sign_in_was_ended_adds_no_way_back_in() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, info, signed) = register_with(&state, "sam").await;
    remember(&mut c, &signed).await.unwrap();
    assert_eq!(device_keys(&state, info.id).await, 1, "the control");
    let AccountReply::TotpSetup { secret, sealed, .. } =
        asks(&mut c, AccountRequest::TotpSetup).await
    else {
        panic!("TotpSetup")
    };
    let secret = l4f_accounts::totp::base32_decode(&secret).unwrap();

    // `voipc-server admin reset-2fa sam`
    let relay = state.accounts.clone().unwrap();
    let ctx = relay.ctx(HOME, "test");
    let id = AccountId(info.id);
    relay.accounts.reset_2fa_as_host(&ctx, id).await.unwrap();
    assert_eq!(device_keys(&state, info.id).await, 0);

    let why = remember(&mut c, &signed).await.err().expect("no device");
    assert!(why.contains("signed out"), "{why}");
    assert_eq!(device_keys(&state, info.id).await, 0);
    let now = l4f_accounts::util::now() / 30;
    for ask in [
        AccountRequest::TotpEnable {
            sealed,
            code: format!("{:06}", l4f_accounts::totp::code_at(&secret, now)),
        },
        AccountRequest::ProviderStart {
            kind: voipc_protocol::types::ProviderKind::Discord,
            link: true,
            secret: None,
            totp: None,
            recovery_code: None,
        },
    ] {
        let r = asks(&mut c, ask).await;
        assert!(
            matches!(&r, AccountReply::Error { reason, .. } if reason.contains("signed out")),
            "{r:?}"
        );
    }
    let user = relay.store().user_by_id(id).await.unwrap().unwrap();
    assert!(!l4f_accounts::service::has_second_factor(&user));
}

/// A lost device stands at the last step of its sign-in when its owner forgets it: the step it
/// then takes does not bring it in.
#[tokio::test]
async fn a_device_forgotten_during_its_sign_in_does_not_stay() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, _, signed) = register_with(&state, "sam").await;
    let key = remember(&mut c, &signed).await.unwrap();
    let device_id = key.device_id.to_vec();
    let method = Method::Device {
        key,
        relay_id: signed.relay_id,
        dek: signed.vault.dek(),
    };
    let (mut m, first) = SignIn::start("sam", method, PROTOCOL_VERSION, APP_VERSION);
    m.bind(Binding::Tls(TEST_BIND));
    let mut lost = open_raw(&state, &first).await;
    let vault = loop {
        let msg = lost.next().await.expect("the next step");
        if matches!(msg, ServerMessage::AuthStep(AuthStep::Vault { .. })) {
            break msg;
        }
        for step in m.on_message(&msg).unwrap() {
            let Step::Send(out) = step else {
                panic!("not a step of this")
            };
            lost.send(&out).await;
        }
    };

    let r = asks(&mut c, AccountRequest::DeviceForget { device_id }).await;
    assert!(matches!(r, AccountReply::DeviceForgotten), "{r:?}");
    m.on_message(&vault).unwrap();
    let ik = m.identity().unwrap().public_key().serialize().to_vec();
    let keys = m.keys(PreKeyBundleData {
        identity_key: ik,
        ..bundle()
    });
    lost.send(&keys).await;
    let gone = lost
        .expect("Disconnected", |m| {
            matches!(
                m,
                ServerMessage::Disconnected { .. } | ServerMessage::ChannelList { .. }
            )
        })
        .await;
    assert!(
        matches!(&gone, ServerMessage::Disconnected { reason } if reason.contains("Sign in again")),
        "{gone:?}"
    );
}

/// Having opened the vault after a provider's sign-in counts as a password given then: for the
/// same time, not for as long as the connection lasts.
#[tokio::test]
async fn an_opened_vault_counts_as_recent_for_a_quarter_of_an_hour() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, info, _) = register_with(&state, "sam").await;
    let sid = *state.account_sessions.get(&info.id).unwrap();
    let opened = |minutes: u64| {
        let mut s = state.sessions.get_mut(&sid).unwrap();
        let a = s.account.as_mut().unwrap();
        // No recent password, as after a provider's sign-in
        a.info.auth_at = 0;
        a.vault_proven = Some(std::time::Instant::now() - Duration::from_secs(60 * minutes));
    };
    opened(14);
    let r = asks(&mut c, AccountRequest::DeviceChallenge).await;
    assert!(matches!(r, AccountReply::DeviceChallenge { .. }), "{r:?}");
    opened(16);
    let r = asks(&mut c, AccountRequest::DeviceChallenge).await;
    assert!(matches!(r, AccountReply::Error { .. }), "{r:?}");
}

/// The owner replaces a recovery key somebody found, who has a reset waiting for its answer
/// (two minutes): the old key's proof counts for nothing any more.
#[tokio::test]
async fn a_reset_under_way_is_held_to_the_new_recovery_key() {
    use voipc_crypto::account::{recovery_parse, reset_key};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_c, info, signed) = register_with(&state, "joe").await;
    let found = recovery_parse(signed.recovery.as_ref().unwrap()).unwrap();
    let method = Method::Reset {
        recovery: zeroize::Zeroizing::new(found),
        password: zeroize::Zeroizing::new("a brand new password".into()),
    };
    let (mut m, first) = SignIn::start("joe", method, PROTOCOL_VERSION, APP_VERSION);
    m.bind(Binding::Tls(TEST_BIND));
    let mut thief = open_raw(&state, &first).await;
    let challenge = thief.next().await.unwrap();

    // What `RecoveryKeyNew` does
    let relay = state.accounts.clone().unwrap();
    let fresh = [7u8; 32];
    let id = AccountId(info.id);
    let version = |blobs: &[VaultBlob], k: &str| blobs.iter().find(|b| b.k == k).unwrap().version;
    let held = relay.vault(id).await.unwrap();
    for (k, v) in [
        ("slot.recovery", signed.vault.recovery_slot(&fresh).v),
        (
            "slot.reset",
            reset_key(&fresh, &signed.relay_id, "joe").to_vec(),
        ),
    ] {
        let put = relay
            .store()
            .put_blob(id, "voipc", k, &v, version(&held, k), 1 << 20)
            .await
            .unwrap();
        assert!(matches!(put, l4f_accounts::store::PutBlob::Done(_)));
    }

    for step in m.on_message(&challenge).unwrap() {
        let Step::Send(out) = step else {
            panic!("no codes here")
        };
        thief.send(&out).await;
    }
    let answer = thief.next().await.unwrap();
    assert!(
        matches!(&answer, ServerMessage::AuthError { reason } if reason.contains("recovery key")),
        "{answer:?}"
    );
    sign_in_password(&state, "joe").await;
}

/// l4f writes a new password before it ends what knew the old one. An error in between leaves
/// the new password in place, so the vault must open with that one.
#[tokio::test]
async fn a_password_that_changed_before_the_error_keeps_its_vault_slot() {
    use voipc_crypto::account::{derive_from_master, stretch, LoginKey};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, info, signed) = register_with(&state, "ned").await;
    remember(&mut c, &signed).await.unwrap();
    let relay = state.accounts.clone().unwrap();
    let ctx = relay.ctx(HOME, "test");
    let id = AccountId(info.id);
    let change = |password: &'static str, stuck: bool| {
        let new = stretch(password, &signed.relay_id, "ned");
        let slot = signed
            .vault
            .pass_slot(&derive_from_master(&new).vault_key)
            .v;
        let key = LoginKey::from_master(&new).public_key().to_vec();
        let (relay, ctx) = (&relay, &ctx);
        async move {
            let vault = relay.vault(id).await.unwrap();
            crate::accounts::replace_pass_slot(relay, id, &vault, &slot, || async {
                let key: [u8; 32] = key.try_into().unwrap();
                relay.accounts.hostkey_set_as_host(ctx, id, &key).await?;
                assert!(!stuck, "the trigger stops it");
                Err(l4f_accounts::service::Error::Invalid("late"))
            })
            .await
        }
    };
    let enter = |password: &'static str| {
        let state = state.clone();
        async move {
            let method = Method::Password {
                password: zeroize::Zeroizing::new(password.into()),
            };
            let (mut m, first) = SignIn::start("ned", method, PROTOCOL_VERSION, APP_VERSION);
            m.bind(Binding::Tls(TEST_BIND));
            let mut link = open_raw(&state, &first).await;
            drive(&mut link, &mut m).await?;
            m.finish().map(|signed| (signed.vault.dek(), link))
        }
    };

    change("another good password", false).await.unwrap();
    // Held open: its session is what the database cannot end below
    let (dek, _link) = enter("another good password").await.unwrap();
    assert_eq!(dek, signed.vault.dek());
    assert_eq!(device_keys(&state, info.id).await, 0);

    // A database that cannot end the sessions: said, and the vault opens all the same
    crate::accounts::raw(
        &relay,
        "CREATE TRIGGER stuck BEFORE DELETE ON acct_sessions BEGIN SELECT RAISE(ABORT, 'stuck'); END",
    )
    .await
    .unwrap();
    let why = change("a third good password", true).await.unwrap_err();
    assert!(why.contains("was changed"), "{why}");
    crate::accounts::raw(&relay, "DROP TRIGGER stuck")
        .await
        .unwrap();
    let (dek, _link) = enter("a third good password").await.unwrap();
    assert_eq!(dek, signed.vault.dek());
}

/// A sign-in with the old password may write its hash anew while a change is under way: l4f then
/// changes nothing and says `NotFound`. The old password still signs in, so the old slot has to
/// be back, though the hash is another one.
#[tokio::test]
async fn a_change_that_lost_to_another_write_of_the_hash_puts_the_old_slot_back() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_c, info, _) = register_with(&state, "ned").await;
    let relay = state.accounts.clone().unwrap();
    let id = AccountId(info.id);
    let slot = |v: &[VaultBlob]| v.iter().find(|b| b.k == "slot.pass").unwrap().v.clone();
    let vault = relay.vault(id).await.unwrap();
    let hash = relay.store().password_hash_of(id).await.unwrap();
    let failed = crate::accounts::replace_pass_slot(&relay, id, &vault, &[1u8; 101], || async {
        let other = test_key().public_key();
        let ctx = relay.ctx(HOME, "test");
        relay.accounts.hostkey_set_as_host(&ctx, id, &other).await?;
        Err(l4f_accounts::service::Error::NotFound)
    })
    .await;
    assert!(failed.is_err(), "it is not told as done");
    assert_ne!(
        relay.store().password_hash_of(id).await.unwrap(),
        hash,
        "control: the hash moved"
    );
    assert_eq!(slot(&relay.vault(id).await.unwrap()), slot(&vault));
}
