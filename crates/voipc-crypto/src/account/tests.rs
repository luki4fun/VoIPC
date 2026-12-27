use super::*;

const RELAY: [u8; 16] = [0x11; 16];

#[test]
fn only_a_providers_own_page_is_opened() {
    for good in [
        "https://discord.com/oauth2/authorize?response_type=code&state=a",
        "https://accounts.google.com/o/oauth2/v2/auth?client_id=x",
        "https://www.facebook.com/v21.0/dialog/oauth?client_id=x",
        "https://www.facebook.com/v22.1/dialog/oauth?client_id=x",
    ] {
        assert!(provider_page_ok(good), "{good}");
    }
    for bad in [
        // Facebook's own host, not its sign-in page (W1-20): its link redirector, a page
        // the relay runs there, and a path a browser folds back to the redirector
        "https://www.facebook.com/l.php?u=https%3A%2F%2Fevil.example%2F",
        "https://www.facebook.com/a.page.the.relay.runs",
        "https://www.facebook.com/v21.0/dialog/oauth/../../l.php?u=x",
        "https://www.facebook.com/v21/dialog/oauth?x",
        "https://www.facebook.com/v.1/dialog/oauth?x",
        "https://www.facebook.com/",
        "https://discord.com.evil.example/oauth2/authorize?x",
        "https://evil.example/https://discord.com/oauth2/authorize?x",
        "http://discord.com/oauth2/authorize?x",
        "https://discord.com/login?next=x",
        "https://www.facebook.com.evil.example/",
        "file:///etc/passwd",
        "https://discord.com/oauth2/authorize?a b",
        "",
    ] {
        assert!(!provider_page_ok(bad), "{bad}");
    }
}

/// The code an app shows covers the whole address: a server in between that may add to it
/// or spell it another way grinds the relay's code in about a second (rc.2 device run).
/// Only l4f's own form is worked out; voipc-server checks l4f's real addresses against it.
#[test]
fn a_code_is_worked_out_only_from_the_address_as_l4f_writes_it() {
    let state = "Ab-_0123456789abcdefgh";
    let challenge = "C".repeat(43);
    let head = |page: &str, id: &str| {
        format!(
            "{page}?response_type=code&client_id={id}&redirect_uri=https%3A%2F%2Fvoipc.example%3A8443%2Faccount%2Foauth%2Fdiscord%2Fcb&state={state}&code_challenge={challenge}&code_challenge_method=S256"
        )
    };
    let discord = head("https://discord.com/oauth2/authorize", "1234567890");
    let google = head(
        "https://accounts.google.com/o/oauth2/v2/auth",
        "123-abc.apps.googleusercontent.com",
    );
    let facebook = head("https://www.facebook.com/v21.0/dialog/oauth", "987654321");
    let ok = format!("{discord}&scope=identify");
    for good in [
        ok.clone(),
        format!("{discord}&scope=identify&prompt=consent"),
        format!("{google}&scope=openid+profile&nonce={state}"),
        format!("{google}&scope=openid+profile&nonce={state}&prompt=login&max_age=0"),
        format!("{facebook}&scope=public_profile"),
        format!("{facebook}&scope=public_profile&auth_type=reauthenticate"),
        // The test lanes' stand-in id
        format!(
            "{}&scope=identify",
            head("https://discord.com/oauth2/authorize", "client")
        ),
    ] {
        assert!(provider_page_exact(&good), "{good}");
    }
    for bad in [
        // What the grind did: one more pair, any name, any value
        format!("{ok}&x=649654"),
        format!("{ok}&"),
        format!("{ok}&scope=identify"),
        ok.replace("&scope=identify", "&scope=identify+email"),
        // Another order, a pair left out, a key twice
        ok.replace(
            "response_type=code&client_id=1234567890",
            "client_id=1234567890&response_type=code",
        ),
        ok.replace("&code_challenge_method=S256", ""),
        ok.replace(
            &format!("&state={state}"),
            &format!("&state={state}&state={state}"),
        ),
        // Another spelling of the same value
        ok.replace("%3A%2F%2F", "%3a%2f%2f"),
        ok.replace("voipc.example", "voipc%2Eexample"),
        ok.replace("voipc.example", "VOIPC.example")
            .replace("client_id=1234567890", "client_id=ABC"),
        ok.replace(state, &format!("{}%41", &state[..19])),
        ok.replace("https%3A", "http%3A"),
        // Another page, or another Facebook version
        facebook.replace("v21.0", "v22.0") + "&scope=public_profile",
        ok.replace(
            "discord.com/oauth2/authorize",
            "discord.com/oauth2/authorize/",
        ),
        format!("{google}&scope=openid+profile"),
        format!("{discord}&scope=identify&prompt=login"),
        String::new(),
    ] {
        assert!(!provider_page_exact(&bad), "{bad}");
    }
}

/// A relay saying an account this device remembers was never opened is hiding
/// its vault, and with it the pins that would catch a swapped key.
#[test]
fn a_remembered_account_is_not_believed_unopened() {
    let signed = |name: &str| {
        ServerMessage::AuthStep(AuthStep::ProviderSigned {
            relay_id: RELAY,
            name: name.into(),
            claim: true,
            has_password: false,
            challenge: vec![0; 32],
            blobs: Vec::new(),
        })
    };
    let machine = || {
        let (mut m, _) = SignIn::start(
            "",
            Method::Provider {
                ticket: vec![],
                invite: None,
            },
            17,
            "test",
        );
        m.remembered_here(vec![("luki".into(), [7; 32])]);
        m
    };
    let err = machine().on_message(&signed("luki")).err().unwrap();
    assert!(err.contains("hiding your vault"), "{err}");
    let steps = machine().on_message(&signed("lukas")).unwrap();
    assert!(matches!(steps[0], Step::ProviderChoice { claim: true, .. }));
}

// ── Pairing, with the relay making everything it can ──

/// A vault the relay wrote itself, which any DEK it picks opens.
fn relays_vault() -> (Vault, Vec<VaultBlob>) {
    let vault = Vault::create(RELAY, "luki");
    let identity = IdentityKeyPair::generate(&mut crate::rng());
    let blobs = vec![vault.seal_item(ITEM_IDENTITY, 1, &identity.serialize())];
    (vault, blobs)
}

/// A machine that asked its other device, and the commitment the relay saw.
fn asking(known: Vec<(String, [u8; 32])>, blobs: Vec<VaultBlob>) -> (SignIn, Vec<u8>) {
    asking_at(20, None, known, blobs)
}

fn asking_at(
    proto: u32,
    b: Option<crate::bind::Binding>,
    known: Vec<(String, [u8; 32])>,
    blobs: Vec<VaultBlob>,
) -> (SignIn, Vec<u8>) {
    let (mut m, _) = SignIn::start(
        "",
        Method::Provider {
            ticket: vec![],
            invite: None,
        },
        proto,
        "test",
    );
    if let Some(b) = b {
        m.bind(b);
    }
    m.remembered_here(known);
    m.on_message(&ServerMessage::AuthStep(AuthStep::ProviderSigned {
        relay_id: RELAY,
        name: "luki".into(),
        claim: false,
        has_password: false,
        challenge: vec![0; 32],
        blobs,
    }))
    .unwrap();
    let ClientMessage::AuthContinue(AuthContinue::PairStart { commitment }) =
        m.pair_start().unwrap()
    else {
        panic!("no ask")
    };
    (m, commitment)
}

/// The answer goes in: the ephemeral key it reveals, and the code it shows.
fn answered(m: &mut SignIn, raw: &[u8]) -> (Vec<u8>, String) {
    let mut steps = m
        .on_message(&ServerMessage::AuthStep(AuthStep::PairNonce {
            nonce: raw.to_vec(),
        }))
        .unwrap();
    let Step::PairCode { code } = steps.pop().unwrap() else {
        panic!("no code")
    };
    let Step::Send(ClientMessage::AuthContinue(AuthContinue::PairReveal { ephemeral, .. })) =
        steps.pop().unwrap()
    else {
        panic!("no reveal")
    };
    (ephemeral, code)
}

fn wrapped(wrapped: Vec<u8>) -> ServerMessage {
    ServerMessage::AuthStep(AuthStep::PairWrapped { wrapped })
}

/// W1-2: with the key public, a relay grinds a second answer offline to any code.
#[test]
fn a_second_answer_to_a_pairing_ends_the_sign_in() {
    let (_, blobs) = relays_vault();
    let (mut m, _) = asking(Vec::new(), blobs);
    let (_, raw) = crate::pair::answer_key();
    answered(&mut m, &raw);
    let (_, again) = crate::pair::answer_key();
    let err = m
        .on_message(&ServerMessage::AuthStep(AuthStep::PairNonce {
            nonce: again,
        }))
        .err()
        .expect("a second answer was taken");
    assert!(err.contains("twice"), "{err}");
}

/// W1-3: the relay holds both keys here, so its wrap opens. Nothing on this
/// device may then sign in until the person says they typed the code.
#[test]
fn a_relay_alone_opens_nothing_without_the_persons_yes() {
    let (vault, blobs) = relays_vault();
    let (mut m, commitment) = asking(Vec::new(), blobs);
    let (own, raw) = crate::pair::answer_key();
    let (ephemeral, code) = answered(&mut m, &raw);
    let wrap =
        crate::pair::wrap_dek(&own, &ephemeral, &vault.dek(), &RELAY, "luki", &commitment).unwrap();
    let steps = m.on_message(&wrapped(wrap)).unwrap();
    let [Step::PairSame { code: asked, .. }] = &steps[..] else {
        panic!("it did more than ask")
    };
    assert_eq!(*asked, code, "it asks about the code it showed");
    assert!(m.identity().is_none(), "the vault stays shut");
    assert!(
        !m.pairing(),
        "the host need not wait for the other device any more"
    );
    // The control: the wrap was good, and only the question held it back
    let steps = m.pair_same(true).unwrap();
    assert!(matches!(
        &steps[..],
        [
            Step::Send(ClientMessage::AuthContinue(
                AuthContinue::ProviderProof { .. }
            )),
            Step::Keys
        ]
    ));
    assert!(m.identity().is_some());
}

/// W1-24: from 22 the identity signs this connection's exporter with the challenge,
/// so a server passing the sign-in on holds a proof for another connection.
#[test]
fn a_providers_proof_is_bound_to_the_connection_from_22() {
    use crate::bind::Binding;
    let opened = |proto, b| {
        let (vault, blobs) = relays_vault();
        let identity =
            IdentityKeyPair::try_from(&vault.open_item(&blobs, ITEM_IDENTITY).unwrap().payload[..])
                .unwrap();
        let (mut m, commitment) = asking_at(proto, b, Vec::new(), blobs);
        let (own, raw) = crate::pair::answer_key();
        let (ephemeral, _) = answered(&mut m, &raw);
        let wrap =
            crate::pair::wrap_dek(&own, &ephemeral, &vault.dek(), &RELAY, "luki", &commitment)
                .unwrap();
        m.on_message(&wrapped(wrap)).unwrap();
        (m.pair_same(true), identity)
    };
    let public = |id: &IdentityKeyPair| id.identity_key().serialize().to_vec();

    let (steps, id) = opened(22, Some(Binding::Tls([5; 32])));
    let steps = steps.unwrap();
    let [Step::Send(ClientMessage::AuthContinue(AuthContinue::ProviderProofBound {
        signature,
        web: false,
    })), Step::Keys] = &steps[..]
    else {
        panic!("no bound proof")
    };
    let ok = |b| provider_proof_bound_ok(&public(&id), &RELAY, "luki", &[0; 32], &b, signature);
    assert!(ok(Binding::Tls([5; 32])));
    // At the far end of a forwarder: the relay's own exporter is another
    assert!(!ok(Binding::Tls([6; 32])));
    assert!(!ok(Binding::Web), "an app's proof is never a browser's");
    assert!(!provider_proof_ok(
        &public(&id),
        &RELAY,
        "luki",
        &[0; 32],
        signature
    ));

    // A browser says so
    let (steps, _) = opened(22, Some(Binding::Web));
    assert!(matches!(
        &steps.unwrap()[..],
        [
            Step::Send(ClientMessage::AuthContinue(
                AuthContinue::ProviderProofBound { web: true, .. }
            )),
            Step::Keys
        ]
    ));
    // A host that said nothing sends nothing
    let (steps, _) = opened(22, None);
    assert!(steps.err().unwrap().contains("Nothing was sent"));
    // An older relay knows the old shape only
    let (steps, _) = opened(21, None);
    assert!(matches!(
        &steps.unwrap()[..],
        [
            Step::Send(ClientMessage::AuthContinue(
                AuthContinue::ProviderProof { .. }
            )),
            Step::Keys
        ]
    ));
}

/// W3: from 22 the password's secret goes nowhere but to an account that has not moved
/// yet (and then the key follows); a relay before 22 gets the old shapes.
#[test]
fn the_password_goes_as_its_login_key_from_22() {
    use crate::bind::{login_ok, Binding};
    let pw = || Zeroizing::new("correct horse battery".to_string());
    let master = stretch("correct horse battery", &RELAY, "luki");
    let key = LoginKey::from_master(&master).public_key();
    let machine = |method: Method, proto: u32| {
        let (mut m, _) = SignIn::start("luki", method, proto, "test");
        m.bind(Binding::Tls([5; 32]));
        m
    };
    // A keyed account: the key over the challenge and this connection
    let mut m = machine(Method::Password { password: pw() }, 22);
    let steps = m
        .on_message(&ServerMessage::AuthStep(AuthStep::KeyChallenge {
            relay_id: RELAY,
            challenge: "tok".into(),
        }))
        .unwrap();
    let [Step::Send(ClientMessage::AuthContinue(AuthContinue::KeySig {
        signature,
        web: false,
    }))] = &steps[..]
    else {
        panic!("no key answer")
    };
    assert!(login_ok(
        &key,
        &RELAY,
        "luki",
        "tok",
        &Binding::Tls([5; 32]),
        signature
    ));
    assert!(!login_ok(
        &key,
        &RELAY,
        "luki",
        "tok",
        &Binding::Tls([6; 32]),
        signature
    ));
    assert!(m.keyed && m.login_key.is_none());
    // Not before 22, and not for anything but a password
    let mut m = machine(Method::Password { password: pw() }, 21);
    assert!(m
        .on_message(&ServerMessage::AuthStep(AuthStep::KeyChallenge {
            relay_id: RELAY,
            challenge: "tok".into(),
        }))
        .is_err());
    let mut m = machine(
        Method::Register {
            password: pw(),
            invite: None,
        },
        22,
    );
    assert!(m
        .on_message(&ServerMessage::AuthStep(AuthStep::KeyChallenge {
            relay_id: RELAY,
            challenge: "tok".into(),
        }))
        .is_err());

    // An account that has not moved: its secret once more, and the key to move it to
    let salt = ServerMessage::AuthStep(AuthStep::Salt {
        relay_id: RELAY,
        pow: None,
    });
    let mut m = machine(Method::Password { password: pw() }, 22);
    let steps = m.on_message(&salt).unwrap();
    assert!(matches!(
        &steps[..],
        [Step::Send(ClientMessage::AuthContinue(
            AuthContinue::Secret { .. }
        ))]
    ));
    assert_eq!((m.login_key, m.keyed), (Some(key), false));
    let mut m = machine(Method::Password { password: pw() }, 21);
    m.on_message(&salt).unwrap();
    assert_eq!(m.login_key, None, "an older relay keeps the secret");

    // Sign-up: the key, never the secret
    let pow = ServerMessage::AuthStep(AuthStep::Salt {
        relay_id: RELAY,
        pow: None,
    });
    let mut m = machine(
        Method::Register {
            password: pw(),
            invite: None,
        },
        22,
    );
    let steps = m.on_message(&pow).unwrap();
    let Step::Send(ClientMessage::AuthContinue(AuthContinue::RegisterKey { login_key, .. })) =
        &steps[0]
    else {
        panic!("no keyed sign-up")
    };
    assert_eq!(login_key[..], key[..]);
    assert!(m.keyed);
    let mut m = machine(
        Method::Register {
            password: pw(),
            invite: None,
        },
        21,
    );
    let steps = m.on_message(&pow).unwrap();
    assert!(matches!(
        &steps[0],
        Step::Send(ClientMessage::AuthContinue(AuthContinue::Register { .. }))
    ));
}

/// W1-24 and W3: a reset is bound to its connection and names the new login key; a
/// code for an account with a second factor goes into the same shape.
#[test]
fn a_reset_is_bound_and_carries_the_key_from_22() {
    use crate::bind::Binding;
    let recovery = [9u8; 32];
    let vault = Vault::create(RELAY, "luki");
    let identity = IdentityKeyPair::generate(&mut crate::rng());
    let blobs = vec![
        vault.recovery_slot(&recovery),
        vault.seal_item(ITEM_IDENTITY, 1, &identity.serialize()),
    ];
    let reset = |proto: u32, second_factor: bool| {
        let (mut m, _) = SignIn::start(
            "luki",
            Method::Reset {
                recovery: Zeroizing::new(recovery),
                password: Zeroizing::new("a brand new password".into()),
            },
            proto,
            "test",
        );
        m.bind(Binding::Tls([5; 32]));
        let steps = m
            .on_message(&ServerMessage::AuthStep(AuthStep::ResetChallenge {
                relay_id: RELAY,
                challenge: vec![1; 32],
                blobs: blobs.clone(),
                second_factor,
            }))
            .unwrap();
        (m, steps)
    };
    let key = LoginKey::from_master(&stretch("a brand new password", &RELAY, "luki")).public_key();
    let public = reset_key(&recovery, &RELAY, "luki");
    let (_, steps) = reset(22, false);
    let [Step::Send(ClientMessage::AuthContinue(AuthContinue::ResetBound {
        key_signature,
        login_key,
        web: false,
        ..
    }))] = &steps[..]
    else {
        panic!("no bound reset")
    };
    assert_eq!(login_key[..], key[..]);
    let ok = |b, k: &[u8]| {
        reset_key_proof_bound_ok(&public, &RELAY, "luki", &[1; 32], k, &b, key_signature)
    };
    assert!(ok(Binding::Tls([5; 32]), &key));
    assert!(!ok(Binding::Tls([6; 32]), &key), "another connection");
    assert!(!ok(Binding::Tls([5; 32]), &[0; 32]), "another key");
    let (m, steps) = reset(22, true);
    assert!(matches!(&steps[..], [Step::NeedTotp]));
    assert!(matches!(
        m.totp("123 456"),
        ClientMessage::AuthContinue(AuthContinue::ResetBound { totp: Some(ref c), .. }) if c == "123456"
    ));
    let (_, steps) = reset(21, false);
    assert!(matches!(
        &steps[..],
        [Step::Send(ClientMessage::AuthContinue(
            AuthContinue::Reset { .. }
        ))]
    ));
}

#[test]
fn a_device_keys_answer_is_bound_to_the_connection_from_22() {
    use crate::bind::Binding;
    let answer = |proto, b: Option<Binding>| {
        let key = DeviceKey::generate();
        let (device, public) = (key.device_id, key.public_key());
        let (mut m, _) = SignIn::start(
            "luki",
            Method::Device {
                key,
                relay_id: RELAY,
                dek: [0; 32],
            },
            proto,
            "test",
        );
        if let Some(b) = b {
            m.bind(b);
        }
        let steps = m.on_message(&ServerMessage::AuthStep(AuthStep::DeviceChallenge {
            relay_id: RELAY,
            challenge: "tok".into(),
        }));
        (steps, device, public)
    };
    let (steps, device, public) = answer(22, Some(Binding::Tls([5; 32])));
    let steps = steps.unwrap();
    let [Step::Send(ClientMessage::AuthContinue(AuthContinue::DeviceSigBound {
        bind,
        web: false,
        ..
    }))] = &steps[..]
    else {
        panic!("no bound answer")
    };
    let ok = |b, challenge: &str, device: &[u8]| {
        crate::bind::devkey_ok(&public, &RELAY, device, challenge, &b, bind)
    };
    assert!(ok(Binding::Tls([5; 32]), "tok", &device));
    assert!(
        !ok(Binding::Tls([6; 32]), "tok", &device),
        "another connection"
    );
    assert!(!ok(Binding::Web, "tok", &device));
    assert!(!ok(Binding::Tls([5; 32]), "other", &device));
    assert!(!ok(Binding::Tls([5; 32]), "tok", &[0; 16]));

    let (steps, ..) = answer(22, Some(Binding::Web));
    assert!(matches!(
        &steps.unwrap()[..],
        [Step::Send(ClientMessage::AuthContinue(
            AuthContinue::DeviceSigBound { web: true, .. }
        ))]
    ));
    let (steps, ..) = answer(22, None);
    assert!(steps.err().unwrap().contains("Nothing was sent"));
    let (steps, ..) = answer(21, None);
    assert!(matches!(
        &steps.unwrap()[..],
        [Step::Send(ClientMessage::AuthContinue(
            AuthContinue::DeviceSig { .. }
        ))]
    ));
}

#[test]
fn a_no_on_the_new_device_ends_the_sign_in_with_nothing_opened() {
    let (vault, blobs) = relays_vault();
    let (mut m, commitment) = asking(Vec::new(), blobs);
    let (own, raw) = crate::pair::answer_key();
    let (ephemeral, _) = answered(&mut m, &raw);
    let wrap =
        crate::pair::wrap_dek(&own, &ephemeral, &vault.dek(), &RELAY, "luki", &commitment).unwrap();
    m.on_message(&wrapped(wrap)).unwrap();
    let err = m.pair_same(false).err().unwrap();
    assert!(err.contains("Nothing was opened"), "{err}");
    assert!(m.identity().is_none());
    assert!(m.pair_same(true).is_err(), "the key is gone with the no");
}

/// W1-3, the swap in an honest run: the code covers the real answer.
#[test]
fn a_swapped_answer_is_refused() {
    let (vault, blobs) = relays_vault();
    let (mut m, commitment) = asking(Vec::new(), blobs);
    let (_, raw) = crate::pair::answer_key();
    let (ephemeral, _) = answered(&mut m, &raw);
    let (relays, _) = crate::pair::answer_key();
    let wrap = crate::pair::wrap_dek(
        &relays,
        &ephemeral,
        &vault.dek(),
        &RELAY,
        "luki",
        &commitment,
    )
    .unwrap();
    let err = m.on_message(&wrapped(wrap)).err().expect("it opened");
    assert!(err.contains("does not open"), "{err}");
}

/// A wrap the machine's own key could open, made before any answer: only the rule
/// stops it, so what it fails with names the rule and not the key.
#[test]
fn a_wrap_before_an_answer_is_refused() {
    let (vault, blobs) = relays_vault();
    let (mut m, commitment) = asking(Vec::new(), blobs);
    let (ephemeral, _) = m.pair.as_ref().unwrap().reveal();
    let (relays, _) = crate::pair::answer_key();
    let wrap = crate::pair::wrap_dek(
        &relays,
        &ephemeral,
        &vault.dek(),
        &RELAY,
        "luki",
        &commitment,
    )
    .unwrap();
    let err = m.on_message(&wrapped(wrap)).err().expect("it opened");
    assert_eq!(err, "unexpected sign-in step");
}

/// A relay can run its own side of a pairing with the old device, so it knows the code
/// that device wants. Its own text in the box the person is reading could be that code.
#[test]
fn a_refused_pairing_shows_only_the_apps_words() {
    let (_, blobs) = relays_vault();
    let (mut m, _) = asking(Vec::new(), blobs);
    let steps = m
        .on_message(&ServerMessage::AuthStep(AuthStep::PairRefused {
            reason: "Your code is 123456. Type it on your other device.".into(),
        }))
        .unwrap();
    let [Step::PairRefused { reason }] = &steps[..] else {
        panic!("no refusal")
    };
    assert!(!reason.contains("123456"), "{reason}");
    assert!(!reason.is_empty());
    // The control: what the relay may say stays as it is, so it tells them apart
    for said in voipc_protocol::messages::PAIR_REFUSALS {
        let (_, blobs) = relays_vault();
        let (mut m, _) = asking(Vec::new(), blobs);
        let steps = m
            .on_message(&ServerMessage::AuthStep(AuthStep::PairRefused {
                reason: said.into(),
            }))
            .unwrap();
        assert!(matches!(&steps[..], [Step::PairRefused { reason }] if reason == said));
    }
}

/// The other ways a relay's words reach the screen, for as long as a person is in
/// a pairing: at the wait, with the code up, and at the new device's question.
#[test]
fn nothing_the_server_writes_shows_during_a_pairing() {
    const CODE: &str = "Your code is 123456. Type it on your other device.";
    let frames = [
        ServerMessage::AuthError {
            reason: CODE.into(),
        },
        ServerMessage::Refused {
            code: 0,
            text: CODE.into(),
            server_protocol: 20,
            server_version: "test".into(),
        },
        ServerMessage::AuthStep(AuthStep::ProviderSignup {
            relay_id: RELAY,
            suggestion: "luki".into(),
            problem: CODE.into(),
            pow: PowChallenge {
                altcha: String::new(),
                ts: String::new(),
            },
        }),
    ];
    for frame in &frames {
        let (_, blobs) = relays_vault();
        let (mut m, _) = asking(Vec::new(), blobs);
        let err = m.on_message(frame).err().expect("it went on");
        assert!(!err.contains("123456"), "waiting: {err}");

        let (_, blobs) = relays_vault();
        let (mut m, _) = asking(Vec::new(), blobs);
        answered(&mut m, &crate::pair::answer_key().1);
        let err = m.on_message(frame).err().expect("it went on");
        assert!(!err.contains("123456"), "with the code up: {err}");

        let (vault, blobs) = relays_vault();
        let (mut m, commitment) = asking(Vec::new(), blobs);
        let (own, raw) = crate::pair::answer_key();
        let (ephemeral, _) = answered(&mut m, &raw);
        let wrap =
            crate::pair::wrap_dek(&own, &ephemeral, &vault.dek(), &RELAY, "luki", &commitment)
                .unwrap();
        m.on_message(&wrapped(wrap)).unwrap();
        let err = m.on_message(frame).err().expect("it went on");
        assert!(!err.contains("123456"), "at the question: {err}");
    }
    // The control: before a pairing, and past the person's yes, the reason counts
    let (mut m, _) = SignIn::start(
        "",
        Method::Provider {
            ticket: vec![],
            invite: None,
        },
        20,
        "test",
    );
    assert_eq!(m.on_message(&frames[0]).err().unwrap(), CODE);
    let (vault, blobs) = relays_vault();
    let (mut m, commitment) = asking(Vec::new(), blobs);
    let (own, raw) = crate::pair::answer_key();
    let (ephemeral, _) = answered(&mut m, &raw);
    let wrap =
        crate::pair::wrap_dek(&own, &ephemeral, &vault.dek(), &RELAY, "luki", &commitment).unwrap();
    m.on_message(&wrapped(wrap)).unwrap();
    m.pair_same(true).unwrap();
    assert_eq!(m.on_message(&frames[0]).err().unwrap(), CODE);
}

/// The browser asks the person without waiting for the answer, so a frame can land
/// right behind a refusal. It counts as the pairing's until the person next acts.
#[test]
fn a_refusal_keeps_the_servers_words_off_until_the_persons_next_act() {
    const CODE: &str = "Your code is 123456. Type it on your other device.";
    let refused = || {
        ServerMessage::AuthStep(AuthStep::PairRefused {
            reason: voipc_protocol::messages::PAIR_SAID_NO.into(),
        })
    };
    let said = || ServerMessage::AuthError {
        reason: CODE.into(),
    };
    let recovery = [9; 32];
    let (vault, mut blobs) = relays_vault();
    blobs.push(vault.recovery_slot(&recovery));

    // Right behind the refusal, and past a recovery key that does not open
    let (mut m, _) = asking(Vec::new(), blobs.clone());
    m.on_message(&refused()).unwrap();
    assert!(m.mid_pairing());
    assert!(!m.pairing(), "nothing waits on the other device");
    assert!(m.provider_recovery(&[8; 32]).is_err());
    assert!(m.mid_pairing(), "a key that did not open opened nothing");
    let err = m.on_message(&said()).err().expect("it went on");
    assert!(!err.contains("123456"), "{err}");

    // Asking again: still the pairing's
    let (mut m, _) = asking(Vec::new(), blobs.clone());
    m.on_message(&refused()).unwrap();
    m.pair_start().unwrap();
    assert!(m.mid_pairing());

    // The control: a key that opens is the person's act, and the reason counts again
    let (mut m, _) = asking(Vec::new(), blobs.clone());
    m.on_message(&refused()).unwrap();
    m.provider_recovery(&recovery).unwrap();
    assert!(!m.mid_pairing());
    assert_eq!(m.on_message(&said()).err().unwrap(), CODE);

    // And it is not a pairing before one was asked for
    let (mut m, _) = SignIn::start(
        "",
        Method::Provider {
            ticket: vec![],
            invite: None,
        },
        20,
        "test",
    );
    assert!(!m.mid_pairing());
    assert_eq!(m.on_message(&said()).err().unwrap(), CODE);
}

#[test]
fn a_device_that_remembers_the_account_refuses_another_vault() {
    let (vault, blobs) = relays_vault();
    let (mut m, commitment) = asking(vec![("luki".into(), [7; 32])], blobs.clone());
    let (own, raw) = crate::pair::answer_key();
    let (ephemeral, _) = answered(&mut m, &raw);
    let wrap =
        crate::pair::wrap_dek(&own, &ephemeral, &vault.dek(), &RELAY, "luki", &commitment).unwrap();
    let err = m.on_message(&wrapped(wrap)).err().expect("it asked");
    assert!(err.contains("remembers"), "{err}");
    // After `admin reclaim` and a new claim this is an honest answer: it names the way out
    assert!(err.contains("recovery key"), "{err}");
    assert!(err.contains("forget"), "{err}");
    // The control: the key it remembers gets as far as the question
    let (mut m, commitment) = asking(vec![("luki".into(), vault.dek())], blobs);
    let (own, raw) = crate::pair::answer_key();
    let (ephemeral, _) = answered(&mut m, &raw);
    let wrap =
        crate::pair::wrap_dek(&own, &ephemeral, &vault.dek(), &RELAY, "luki", &commitment).unwrap();
    let steps = m.on_message(&wrapped(wrap)).unwrap();
    assert!(matches!(&steps[..], [Step::PairSame { known_as, .. }] if known_as.is_empty()));
}

/// A name the relay spells another way passes both checks by name: the person
/// sees it, at the choice and at the question.
#[test]
fn a_renamed_account_is_named_on_screen() {
    let (vault, blobs) = relays_vault();
    let (mut m, _) = SignIn::start(
        "",
        Method::Provider {
            ticket: vec![],
            invite: None,
        },
        20,
        "test",
    );
    m.remembered_here(vec![("deedee".into(), [7; 32])]);
    let steps = m
        .on_message(&ServerMessage::AuthStep(AuthStep::ProviderSigned {
            relay_id: RELAY,
            name: "luki".into(),
            claim: false,
            has_password: false,
            challenge: vec![0; 32],
            blobs,
        }))
        .unwrap();
    assert!(
        matches!(&steps[..], [Step::ProviderChoice { known_as, .. }] if known_as == "deedee"),
        "at the choice"
    );
    let ClientMessage::AuthContinue(AuthContinue::PairStart { commitment }) =
        m.pair_start().unwrap()
    else {
        panic!("no ask")
    };
    let (own, raw) = crate::pair::answer_key();
    let (ephemeral, _) = answered(&mut m, &raw);
    let wrap =
        crate::pair::wrap_dek(&own, &ephemeral, &vault.dek(), &RELAY, "luki", &commitment).unwrap();
    let steps = m.on_message(&wrapped(wrap)).unwrap();
    assert!(
        matches!(&steps[..], [Step::PairSame { known_as, .. }] if known_as == "deedee"),
        "and at the question"
    );
}

#[test]
fn nothing_to_say_about_a_name_or_a_device_it_knows() {
    for known in [Vec::new(), vec![("luki".to_string(), [7u8; 32])]] {
        let (_, blobs) = relays_vault();
        let (mut m, _) = SignIn::start(
            "",
            Method::Provider {
                ticket: vec![],
                invite: None,
            },
            20,
            "test",
        );
        m.remembered_here(known);
        let steps = m
            .on_message(&ServerMessage::AuthStep(AuthStep::ProviderSigned {
                relay_id: RELAY,
                name: "luki".into(),
                claim: false,
                has_password: false,
                challenge: vec![0; 32],
                blobs,
            }))
            .unwrap();
        assert!(
            matches!(&steps[..], [Step::ProviderChoice { known_as, .. }] if known_as.is_empty())
        );
    }
}

#[test]
fn a_pairing_refused_forgets_what_it_held() {
    let (vault, blobs) = relays_vault();
    let (mut m, commitment) = asking(Vec::new(), blobs);
    assert!(m.pairing(), "the relay waits for a person now");
    let (own, raw) = crate::pair::answer_key();
    let (ephemeral, _) = answered(&mut m, &raw);
    assert!(m.pairing());
    let wrap =
        crate::pair::wrap_dek(&own, &ephemeral, &vault.dek(), &RELAY, "luki", &commitment).unwrap();
    m.on_message(&wrapped(wrap)).unwrap();
    let steps = m
        .on_message(&ServerMessage::AuthStep(AuthStep::PairRefused {
            reason: "no".into(),
        }))
        .unwrap();
    assert!(matches!(steps[0], Step::PairRefused { .. }));
    assert!(!m.pairing());
    assert!(m.pair_same(true).is_err(), "the key went with it");
}

/// A relay saying "you are in" with the question still up: nothing was opened, and
/// no claim went out, so there is nothing to be in with.
#[test]
fn an_early_sign_in_finishes_nothing() {
    let (vault, blobs) = relays_vault();
    let (mut m, commitment) = asking(Vec::new(), blobs);
    let (own, raw) = crate::pair::answer_key();
    let (ephemeral, _) = answered(&mut m, &raw);
    let wrap =
        crate::pair::wrap_dek(&own, &ephemeral, &vault.dek(), &RELAY, "luki", &commitment).unwrap();
    m.on_message(&wrapped(wrap)).unwrap();
    assert!(m.finish().is_err(), "at the new device's question");

    let (mut m, _) = SignIn::start(
        "",
        Method::Provider {
            ticket: vec![],
            invite: None,
        },
        20,
        "test",
    );
    m.on_message(&ServerMessage::AuthStep(AuthStep::ProviderSigned {
        relay_id: RELAY,
        name: "luki".into(),
        claim: true,
        has_password: false,
        challenge: vec![0; 32],
        blobs: Vec::new(),
    }))
    .unwrap();
    m.provider_claim_key().unwrap();
    assert!(m.finish().is_err(), "at the first vault's key");
}

/// W1-10: a refusal after the store must not leave a key nobody saw.
#[test]
fn no_claim_goes_out_before_the_key_was_asked_for() {
    let (mut m, _) = SignIn::start(
        "",
        Method::Provider {
            ticket: vec![],
            invite: None,
        },
        20,
        "test",
    );
    m.on_message(&ServerMessage::AuthStep(AuthStep::ProviderSigned {
        relay_id: RELAY,
        name: "luki".into(),
        claim: true,
        has_password: false,
        challenge: vec![0; 32],
        blobs: Vec::new(),
    }))
    .unwrap();
    assert!(m.provider_claim().is_err(), "no key on screen yet");
    // The control: after the key, it goes, and the key does not show a second time
    let key = m.provider_claim_key().unwrap();
    assert!(recovery_parse(&key).is_some(), "{key}");
    let steps = m.provider_claim().unwrap();
    let [Step::Send(ClientMessage::AuthContinue(AuthContinue::Claim { vault, .. })), Step::Keys] =
        &steps[..]
    else {
        panic!("no claim")
    };
    assert!(
        Vault::open_with_recovery(RELAY, "luki", vault, &recovery_parse(&key).unwrap()).is_ok(),
        "the key on screen is the key to what goes out"
    );
    assert!(m.provider_claim().is_err(), "once");
    m.relay_id = Some(RELAY);
    assert_eq!(m.finish().unwrap().recovery, None);
}

#[test]
fn names_follow_the_relays_rules() {
    assert_eq!(normalize_name("  Luki_4Fun ").unwrap(), "luki_4fun");
    for bad in ["ab", "luki#0420", "-luki", "1234", "zoë", &"x".repeat(33)] {
        assert!(normalize_name(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn the_two_keys_differ_and_depend_on_relay_and_name() {
    let a = derive("correct horse battery", &RELAY, "luki");
    assert_ne!(
        a.auth_secret, *a.vault_key,
        "the relay's secret never opens the vault"
    );
    assert_eq!(
        a.auth_secret,
        derive("correct horse battery", &RELAY, "luki").auth_secret
    );
    assert_ne!(
        a.auth_secret,
        derive("correct horse battery", &[0x12; 16], "luki").auth_secret
    );
    assert_ne!(
        a.auth_secret,
        derive("correct horse battery", &RELAY, "lukas").auth_secret
    );
}

/// Pins the derivation: a client that changes it locks every account out.
#[test]
fn derivation_known_answer() {
    let d = derive("correct horse battery", &RELAY, "luki");
    assert_eq!(hex(&d.auth_secret), KNOWN_AUTH);
    assert_eq!(hex(&*d.vault_key), KNOWN_VAULT);
}
// From Python's hashlib (pbkdf2_hmac + HKDF by hand), not from this code.
const KNOWN_AUTH: &str = "5ebcb75c54d09c37dc8603074d746268309cc2cc23c229028dc5fe0b753f134b";
const KNOWN_VAULT: &str = "250f45306cdf7e0bac6cdbf8081604c2109ea0517464655e88bd2ac18750c965";

#[test]
fn a_vault_opens_with_the_password_or_the_recovery_key_and_nothing_else() {
    let v = Vault::create(RELAY, "luki");
    let d = derive("pw-pw-pw-pw", &RELAY, "luki");
    let rec = random::<32>();
    let identity = IdentityKeyPair::generate(&mut crate::rng());
    let blobs = vec![
        v.pass_slot(&d.vault_key),
        v.recovery_slot(&rec),
        v.seal_item(ITEM_IDENTITY, 1, &identity.serialize()),
    ];

    let by_pw = Vault::open_with_password(RELAY, "luki", &blobs, &d.vault_key).unwrap();
    assert_eq!(by_pw.dek(), v.dek());
    let by_rec = Vault::open_with_recovery(
        RELAY,
        "luki",
        &blobs,
        &recovery_parse(&recovery_text(&rec)).unwrap(),
    )
    .unwrap();
    assert_eq!(by_rec.dek(), v.dek());
    assert_eq!(
        by_rec.open_item(&blobs, ITEM_IDENTITY).unwrap().payload,
        identity.serialize().to_vec()
    );

    assert_eq!(
        Vault::open_with_password(RELAY, "luki", &blobs, &[0; 32]).err(),
        Some(VaultError::WrongKey)
    );
    // Bound to the relay and the name: the relay cannot hand it to another account.
    assert_eq!(
        Vault::open_with_password(RELAY, "lukas", &blobs, &d.vault_key).err(),
        Some(VaultError::WrongKey)
    );
    assert_eq!(
        Vault::open_with_password([0x12; 16], "luki", &blobs, &d.vault_key).err(),
        Some(VaultError::WrongKey)
    );
    // An item renamed is an item that does not open.
    let mut moved = blobs.clone();
    moved[2].k = "item.pins".into();
    assert_eq!(
        by_pw.open_item(&moved, "item.pins").err(),
        Some(VaultError::Corrupt)
    );
    let mut flipped = blobs;
    let last = flipped[2].v.len() - 1;
    flipped[2].v[last] ^= 1;
    assert_eq!(
        by_pw.open_item(&flipped, ITEM_IDENTITY).err(),
        Some(VaultError::Corrupt)
    );

    // A newer VoIPC's item is told apart from a damaged one, by its first
    // byte or by the format inside: never mistaken for "missing" and
    // replaced.
    let mut newer = vec![v.seal_item("item.x", 3, b"p")];
    let item = by_pw.open_item(&newer, "item.x").unwrap();
    assert_eq!((item.gen, item.payload.as_slice()), (3, &b"p"[..]));
    newer[0].v[0] = 3;
    assert_eq!(
        by_pw.open_item(&newer, "item.x").err(),
        Some(VaultError::Newer)
    );
    let mut inner = (ITEM_FORMAT + 1).to_be_bytes().to_vec();
    inner.extend_from_slice(&[0; 8]);
    let (iv, ct) = seal(&v.dek, &v.item_aad("item.x"), &inner);
    let blob = VaultBlob {
        k: "item.x".into(),
        v: [&[ITEM_V2][..], &v.dek_id(), &iv, &ct].concat(),
        version: 1,
    };
    assert_eq!(
        by_pw.open_item(&[blob], "item.x").err(),
        Some(VaultError::Newer)
    );
}

#[test]
fn pins_trust_the_first_key_and_report_a_change_once() {
    let mut p = Pins::default();
    let (a, b) = ([1u8; 16], [2u8; 16]);
    assert_eq!(p.check(&a, "ann", &[5; 33]), PinCheck::New);
    assert_eq!(p.check(&a, "ann", &[5; 33]), PinCheck::Same);
    assert_eq!(p.check(&a, "ann", &[6; 33]), PinCheck::Changed);
    assert_eq!(p.check(&a, "ann", &[6; 33]), PinCheck::Same, "told once");
    let mut other = Pins::default();
    other.check(&b, "ben", &[7; 33]);
    other.check(&a, "ann", &[5; 33]);
    p.merge(Pins::from_bytes(&other.to_bytes()).unwrap());
    assert_eq!(p.len(), 2);
    assert_eq!(
        p.check(&a, "ann", &[5; 33]),
        PinCheck::Same,
        "theirs wins in a merge"
    );
}

#[test]
fn a_server_claiming_another_servers_relay_id_gets_nothing_of_the_password() {
    let salt = |relay_id| {
        ServerMessage::AuthStep(AuthStep::Salt {
            relay_id,
            pow: None,
        })
    };
    let start = || {
        SignIn::start(
            "ann",
            Method::Password {
                password: Zeroizing::new("correct horse battery".into()),
            },
            11,
            "t",
        )
        .0
    };
    let mut m = start();
    m.expect_relay(None, vec![([7; 16], "home.example:9987".into())]);
    let e = m.on_message(&salt([7; 16])).err().expect("refused");
    assert!(
        e.contains("home.example:9987") && e.contains("forget its account id"),
        "{e}"
    );
    let mut m = start();
    m.expect_relay(Some([1; 16]), Vec::new());
    assert!(m
        .on_message(&salt([2; 16]))
        .err()
        .expect("refused")
        .contains("changed"));
    let mut m = start();
    m.expect_relay(Some([1; 16]), vec![([7; 16], "home.example:9987".into())]);
    let steps = m.on_message(&salt([1; 16])).unwrap();
    assert!(
        matches!(
            steps[..],
            [Step::Send(ClientMessage::AuthContinue(
                AuthContinue::Secret { .. }
            ))]
        ),
        "the known id signs in"
    );
}

/// S-013: a name an honest relay never hands out is a warning, not a
/// new contact, however it looks; a name as relays write it is not.
#[test]
fn a_look_alike_name_from_the_relay_is_a_warning() {
    let mut p = Pins::default();
    let (alice, fake) = ([1u8; 16], [9u8; 16]);
    assert_eq!(p.check(&alice, "alice", &[5; 33]), PinCheck::New);
    // A Cyrillic а, a fresh id and a key of its own
    assert_eq!(p.check(&fake, "\u{430}lice", &[6; 33]), PinCheck::Replaced);
    assert_eq!(
        p.check(&fake, "\u{430}lice", &[6; 33]),
        PinCheck::Same,
        "told once"
    );
    for bad in ["al ice", "a\u{200b}lice", "_alice", "12345", "al"] {
        let mut p = Pins::default();
        assert!(p.check(&fake, bad, &[6; 33]).warns(), "{bad:?}");
    }
    let mut p = Pins::default();
    assert_eq!(p.check(&alice, " Alice_01 ", &[5; 33]), PinCheck::New);
    assert_eq!(p.check(&[2; 16], "", &[7; 33]), PinCheck::New, "no name");
}

#[test]
fn a_name_that_turns_up_under_another_account_is_a_change() {
    let mut p = Pins::default();
    let (bob, fake) = ([1u8; 16], [9u8; 16]);
    assert_eq!(p.check(&bob, "bob", &[5; 33]), PinCheck::New);
    // The relay shows "bob" under a fresh id, with a key of its own: no
    // pin by id, but the name was bob's.
    assert_eq!(p.check(&fake, "Bob", &[6; 33]), PinCheck::Replaced);
    assert_eq!(p.check(&fake, "bob", &[6; 33]), PinCheck::Same, "told once");
    assert_eq!(
        p.check(&bob, "bob", &[5; 33]),
        PinCheck::Replaced,
        "and back again is a change too"
    );
    assert_eq!(
        p.check(&[3; 16], "", &[7; 33]),
        PinCheck::New,
        "no name: the key alone"
    );
}

#[test]
fn both_sides_see_the_same_safety_number_and_another_key_changes_it() {
    let (a, b) = (
        IdentityKeyPair::generate(&mut crate::rng()),
        IdentityKeyPair::generate(&mut crate::rng()),
    );
    let (ka, kb) = (a.public_key().serialize(), b.public_key().serialize());
    let ab = safety_number(&[1; 16], &ka, &[2; 16], &kb).unwrap();
    let ba = safety_number(&[2; 16], &kb, &[1; 16], &ka).unwrap();
    assert_eq!(ab, ba);
    assert_eq!(ab.len(), 60 + 11, "12 groups of five");
    let m = IdentityKeyPair::generate(&mut crate::rng());
    assert_ne!(
        ab,
        safety_number(&[1; 16], &ka, &[2; 16], &m.public_key().serialize()).unwrap(),
        "a relay's key shows"
    );
}

#[test]
fn recovery_keys_read_back_however_they_are_typed() {
    let k = random::<32>();
    let t = recovery_text(&k);
    assert_eq!(t.len(), 52 + 12, "52 Base32 characters in groups of four");
    assert_eq!(recovery_parse(&t), Some(k));
    assert_eq!(recovery_parse(&t.to_lowercase().replace('-', " ")), Some(k));
    assert_eq!(recovery_parse("AAAA"), None);
}

#[test]
fn a_device_key_signs_what_l4f_checks() {
    let key = DeviceKey::generate();
    let sig = key.sign(&RELAY, "token");
    let mut m = b"l4f-devkey-v1\0".to_vec();
    m.extend_from_slice(origin(&RELAY).as_bytes());
    m.push(0);
    m.extend_from_slice(&key.device_id);
    m.push(0);
    m.extend_from_slice(&Sha256::digest(b"token"));
    let pk = ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key.public_key());
    assert!(pk.verify(&m, &sig).is_ok());
    let again = DeviceKey::from_parts(key.device_id, key.pkcs8().to_vec()).unwrap();
    assert_eq!(again.public_key(), key.public_key());
}

/// A relay before 1.9 has no invited resume, and refuses the message outright:
/// there the invite stays behind, and the sign-in goes on without one.
#[test]
fn an_invite_goes_along_only_to_a_relay_that_knows_it() {
    let start = |proto| {
        let method = Method::Provider {
            ticket: vec![1],
            invite: Some("code".into()),
        };
        let (_, first) = SignIn::start("", method, proto, "test");
        match first {
            ClientMessage::Authenticate { account, .. } => account.unwrap(),
            other => panic!("{other:?}"),
        }
    };
    assert!(matches!(
        start(18),
        AccountStart::ProviderResumeInvited { invite, .. } if invite == "code"
    ));
    assert!(matches!(start(17), AccountStart::ProviderResume { .. }));
}

#[test]
fn the_mark_of_a_reconnect_comes_off_the_version_it_rode_on() {
    let auto = sign_in_version("1.18.0-rc.8", true);
    assert_eq!(auto_mark_off(&auto), ("1.18.0-rc.8", true));
    let by_hand = sign_in_version("1.18.0-rc.8", false);
    assert_eq!(by_hand, "1.18.0-rc.8", "what every relay has seen so far");
    assert_eq!(auto_mark_off(&by_hand), ("1.18.0-rc.8", false));
}
