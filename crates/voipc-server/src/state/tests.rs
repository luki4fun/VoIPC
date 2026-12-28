use super::test_support::*;
use super::*;
#[allow(unused_imports)]
use crate::config::ServerConfig;
#[allow(unused_imports)]
use crate::settings::ServerSettings;

// ── RateLimiter ────────────────────────────────────────────────────

#[test]
fn rate_limiter_fresh_allows() {
    let mut rl = RateLimiter::new(5.0, 5.0);
    for _ in 0..5 {
        assert!(rl.try_consume());
    }
}

#[test]
fn rate_limiter_exhausted_denies() {
    let mut rl = RateLimiter::new(3.0, 1.0);
    for _ in 0..3 {
        assert!(rl.try_consume());
    }
    assert!(!rl.try_consume());
}

#[test]
fn rate_limiter_refill() {
    let mut rl = RateLimiter::new(2.0, 100.0);
    assert!(rl.try_consume());
    assert!(rl.try_consume());
    assert!(!rl.try_consume());
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(rl.try_consume());
}

#[test]
fn rate_limiter_cap() {
    let mut rl = RateLimiter::new(3.0, 100.0);
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(rl.try_consume());
    assert!(rl.try_consume());
    assert!(rl.try_consume());
    assert!(!rl.try_consume());
}

// ── Wrong tokens ───────────────────────────────────────────────────

/// A flood of addresses with a wrong token each fills the table past the size it is swept at:
/// the walk over all of it runs on its timer, not at every wrong token.
#[test]
fn the_token_table_is_swept_on_a_timer_not_on_every_wrong_token() {
    let state = make_state();
    let wrong = |n: u32| {
        state.token_guess_failed(TokenDoor::Admin, std::net::Ipv4Addr::from(n).into());
    };
    let threshold = crate::ConnLimits::MAX_RATE_ENTRIES as u32;
    (0..=threshold).for_each(wrong);
    let before = *state.token_sweep.lock().unwrap();
    wrong(threshold + 1);
    assert_eq!(*state.token_sweep.lock().unwrap(), before, "swept too soon");

    // Once one is due, it runs; no budget is whole again, so every entry stays
    *state.token_sweep.lock().unwrap() = Instant::now() - crate::ConnLimits::RATE_ENTRY_TTL;
    wrong(threshold + 2);
    assert!(*state.token_sweep.lock().unwrap() > before);
    assert_eq!(state.token_failures.len() as u32, threshold + 3);
}

// ── ServerState basics ─────────────────────────────────────────────

#[test]
fn new_has_general_channel() {
    let state = make_state();
    let channels = state.channels.blocking_read();
    let general = channels.get(&0).expect("General channel should exist");
    assert_eq!(general.info.name, "General");
    assert_eq!(general.info.channel_id, 0);
    assert!(general.info.created_by.is_none());
}

#[test]
fn new_empty_sessions() {
    let state = make_state();
    assert_eq!(state.user_count(), 0);
    assert!(state.sessions.is_empty());
}

#[test]
fn id_generation_increments() {
    let state = make_state();
    assert_eq!(state.next_user_id(), 1);
    assert_eq!(state.next_user_id(), 2);
    assert_eq!(state.next_user_id(), 3);
    assert_eq!(state.next_channel_id(), 1);
    assert_eq!(state.next_channel_id(), 2);
}

#[test]
fn username_taken() {
    let state = make_state();
    assert!(!state.username_to_session.contains_key("alice"));
    add_user(&state, "alice");
    assert!(state.username_to_session.contains_key("alice"));
    assert!(!state.username_to_session.contains_key("bob"));
}

// ── Channel operations ─────────────────────────────────────────────

/// W3-32: a temporary channel went by a copy of the name rule that had drifted from
/// `layout::name_taken`, and refused a text `general` that one from the panel may have.
#[tokio::test]
async fn a_temporary_channel_goes_by_the_one_name_rule() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let lobby = state.channels.read().await[&0].info.name.to_lowercase();
    let made = |name: String, text: bool| {
        state.create_channel(name, None, ProximityMode::Off, false, text, uid)
    };
    assert!(
        made(lobby.clone(), true).await.is_ok(),
        "text beside the lobby"
    );
    assert!(
        made(lobby.to_uppercase(), false).await.is_err(),
        "the control: voice"
    );
    assert!(made("Open".into(), false).await.is_ok());
    assert!(
        made("open".into(), true).await.is_err(),
        "any other name, whatever the kind"
    );
}

#[tokio::test]
async fn validate_join_open_channel() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let ch = state
        .create_channel("Open".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    assert!(state.validate_join(ch.channel_id, None, uid).await.is_ok());
}

#[tokio::test]
async fn validate_join_wrong_password() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let ch = state
        .create_channel(
            "Priv".into(),
            Some("secret".into()),
            ProximityMode::Off,
            false,
            false,
            uid,
        )
        .await
        .unwrap();
    let (uid2, _) = add_user(&state, "bob");
    let err = state
        .validate_join(ch.channel_id, Some("wrong"), uid2)
        .await;
    assert!(err.unwrap_err().to_string().contains("incorrect"));
}

#[tokio::test]
async fn validate_join_correct_password() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let ch = state
        .create_channel(
            "Priv".into(),
            Some("secret".into()),
            ProximityMode::Off,
            false,
            false,
            uid,
        )
        .await
        .unwrap();
    let (uid2, _) = add_user(&state, "bob");
    assert!(state
        .validate_join(ch.channel_id, Some("secret"), uid2)
        .await
        .is_ok());
}

#[tokio::test]
async fn validate_join_full_channel() {
    let state = make_state();
    let (uid, sid) = add_user(&state, "alice");
    let ch = state
        .create_channel("Small".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    {
        let mut channels = state.channels.write().await;
        channels.get_mut(&ch.channel_id).unwrap().info.max_users = 1;
    }
    state
        .join_channel(uid, sid, ch.channel_id, None)
        .await
        .unwrap();
    let (uid2, _) = add_user(&state, "bob");
    let err = state.validate_join(ch.channel_id, None, uid2).await;
    assert!(err.unwrap_err().to_string().contains("full"));
}

#[tokio::test]
async fn validate_join_invited_bypasses_password() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let ch = state
        .create_channel(
            "Inv".into(),
            Some("secret".into()),
            ProximityMode::Off,
            false,
            false,
            uid,
        )
        .await
        .unwrap();
    let (uid2, _) = add_user(&state, "bob");
    {
        let mut channels = state.channels.write().await;
        channels
            .get_mut(&ch.channel_id)
            .unwrap()
            .invited_users
            .insert(uid2);
    }
    assert!(state.validate_join(ch.channel_id, None, uid2).await.is_ok());
}

#[tokio::test]
async fn join_channel_adds_member() {
    let state = make_state();
    let (uid, sid) = add_user(&state, "alice");
    let ch = state
        .create_channel("Test".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    state
        .join_channel(uid, sid, ch.channel_id, None)
        .await
        .unwrap();
    let channels = state.channels.read().await;
    let channel = channels.get(&ch.channel_id).unwrap();
    assert!(channel.members.contains(&uid));
    assert_eq!(channel.info.user_count, 1);
}

#[tokio::test]
async fn join_channel_clears_invite() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let ch = state
        .create_channel(
            "Test".into(),
            Some("pw".into()),
            ProximityMode::Off,
            false,
            false,
            uid,
        )
        .await
        .unwrap();
    let (uid2, sid2) = add_user(&state, "bob");
    {
        let mut channels = state.channels.write().await;
        channels
            .get_mut(&ch.channel_id)
            .unwrap()
            .invited_users
            .insert(uid2);
    }
    state
        .join_channel(uid2, sid2, ch.channel_id, None)
        .await
        .unwrap();
    let channels = state.channels.read().await;
    assert!(!channels
        .get(&ch.channel_id)
        .unwrap()
        .invited_users
        .contains(&uid2));
}

#[tokio::test]
async fn leave_channel_removes_member() {
    let state = make_state();
    let (uid, sid) = add_user(&state, "alice");
    let ch = state
        .create_channel("Test".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    state
        .join_channel(uid, sid, ch.channel_id, None)
        .await
        .unwrap();
    let (left_ch, count) = state.leave_current_channel(uid, sid).await.unwrap();
    assert_eq!(left_ch, ch.channel_id);
    assert_eq!(count, 0);
}

#[tokio::test]
async fn create_channel_succeeds() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let ch = state
        .create_channel(
            "MyRoom".into(),
            Some("pw".into()),
            ProximityMode::Off,
            false,
            false,
            uid,
        )
        .await
        .unwrap();
    assert_eq!(ch.name, "MyRoom");
    assert!(ch.has_password);
    assert_eq!(ch.created_by, Some(uid));
    assert_eq!(ch.user_count, 0);
}

#[tokio::test]
async fn create_channel_stores_proximity_mode() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let ch = state
        .create_channel(
            "Room".into(),
            None,
            ProximityMode::ThreeD,
            false,
            false,
            uid,
        )
        .await
        .unwrap();
    assert_eq!(ch.proximity, ProximityMode::ThreeD);
}

#[tokio::test]
async fn proximity_kill_switch_refuses_create_and_set() {
    let settings = ServerSettings {
        proximity_enabled: false,
        ..ServerSettings::default()
    };
    let state = make_state_with(settings);
    let (uid, _) = add_user(&state, "alice");

    let err = state
        .create_channel("Room".into(), None, ProximityMode::TwoD, false, false, uid)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("disabled"));

    // An off channel is still fine, but it cannot be switched on later
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    let err = state
        .set_channel_proximity(ch.channel_id, uid, ProximityMode::TwoD, true)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("disabled"));
}

#[tokio::test]
async fn persistent_channels_are_served_off_when_disabled() {
    let entry = ChannelEntry {
        name: "Ingame".into(),
        description: String::new(),
        password: None,
        password_hash: None,
        max_users: 0,
        proximity: ProximityMode::TwoD,
        ..Default::default()
    };
    let on = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        vec![entry.clone()],
        "t".into(),
    );
    assert_eq!(
        on.channels.read().await[&1].info.proximity,
        ProximityMode::TwoD
    );

    let off = ServerState::new(
        &ServerConfig::default(),
        ServerSettings {
            proximity_enabled: false,
            ..ServerSettings::default()
        },
        vec![entry],
        "t".into(),
    );
    assert_eq!(
        off.channels.read().await[&1].info.proximity,
        ProximityMode::Off
    );
}

#[tokio::test]
async fn set_channel_proximity_permissions() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let (other, _) = add_user(&state, "bob");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();

    // Creator may change it
    let updated = state
        .set_channel_proximity(ch.channel_id, uid, ProximityMode::TwoD, false)
        .await
        .unwrap();
    assert_eq!(updated.unwrap().proximity, ProximityMode::TwoD);
    // Asking for the mode it is already in changes nothing, and telling
    // every session on the server about it is the cost that matters.
    assert!(state
        .set_channel_proximity(ch.channel_id, uid, ProximityMode::TwoD, false)
        .await
        .unwrap()
        .is_none());

    // A stranger may not
    assert!(state
        .set_channel_proximity(ch.channel_id, other, ProximityMode::Off, false)
        .await
        .is_err());
    // An admin may
    assert!(state
        .set_channel_proximity(ch.channel_id, other, ProximityMode::ThreeD, true)
        .await
        .is_ok());
    // The General channel never
    assert!(state
        .set_channel_proximity(0, uid, ProximityMode::TwoD, true)
        .await
        .is_err());
}

// ── Channel options: hidden / anonymous / screen share / hide members ──

/// Marks a session as logged in with the admin token.
fn make_admin(state: &ServerState, session_id: SessionId) {
    state.sessions.get_mut(&session_id).unwrap().is_admin = true;
}

#[tokio::test]
async fn an_anonymous_channel_hands_out_pseudonyms() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let (bob, bob_sid) = add_user(&state, "bob");
    let ch = state
        .create_channel(
            "Ingame".into(),
            None,
            ProximityMode::Off,
            true,
            false,
            alice,
        )
        .await
        .unwrap();
    state
        .join_channel(alice, alice_sid, ch.channel_id, None)
        .await
        .unwrap();
    state
        .join_channel(bob, bob_sid, ch.channel_id, None)
        .await
        .unwrap();

    let seen = state.users_in_channel_for(ch.channel_id, bob_sid).await;
    assert_eq!(seen.len(), 2);
    for user in &seen {
        assert!(user.username.starts_with("Guest-"), "{}", user.username);
    }
    // Unique, so two members are never the same person
    assert_ne!(seen[0].username, seen[1].username);
    // Stable while they stay: the list must not reshuffle on every send
    let again = state.users_in_channel_for(ch.channel_id, bob_sid).await;
    assert_eq!(seen[0].username, again[0].username);
    // Even about themselves, so they know what the others see
    let own = state.display_name(bob, bob_sid).await;
    assert!(own.starts_with("Guest-"), "{own}");
}

/// G1: on an honest app nothing an anonymous room tells ties a pseudonym to a person: no
/// role on its rows, its maker named only to them and to admins, and nothing of what they
/// do there on a text roster that shows their name.
#[tokio::test]
async fn an_anonymous_room_tells_no_role_its_maker_or_what_they_do_there() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let (bob, bob_sid) = add_user(&state, "bob");
    let (_adm, adm_sid) = add_user(&state, "admin");
    // Staff behind a pseudonym
    make_admin(&state, alice_sid);
    make_admin(&state, adm_sid);
    let room = state
        .create_channel(
            "Ingame".into(),
            None,
            ProximityMode::Off,
            true,
            false,
            alice,
        )
        .await
        .unwrap();
    for (u, s) in [(alice, alice_sid), (bob, bob_sid)] {
        state
            .join_channel(u, s, room.channel_id, None)
            .await
            .unwrap();
    }
    let seen = state.users_in_channel_for(room.channel_id, bob_sid).await;
    let a = seen.iter().find(|u| u.user_id == alice).unwrap();
    assert!(!a.is_admin && !a.is_moderator && !a.shares_history, "{a:?}");
    // An admin reads it as it is
    let seen = state.users_in_channel_for(room.channel_id, adm_sid).await;
    assert!(seen.iter().find(|u| u.user_id == alice).unwrap().is_admin);
    for (sid, want) in [
        (bob_sid, None),
        (alice_sid, Some(alice)),
        (adm_sid, Some(alice)),
    ] {
        let list = state.channel_list_for(sid).await;
        let c = list
            .iter()
            .find(|c| c.channel_id == room.channel_id)
            .unwrap();
        assert_eq!(c.created_by, want, "seen by {sid}");
    }

    // A text roster with her name says nothing of what she does in the room
    let text = state
        .create_channel("lounge".into(), None, ProximityMode::Off, false, true, bob)
        .await
        .unwrap();
    state
        .join_text_channel(alice, text.channel_id, None)
        .await
        .unwrap();
    let busy = |state: &ServerState| {
        let mut s = state.sessions.get_mut(&alice_sid).unwrap();
        s.is_screen_sharing = true;
        s.is_muted = true;
    };
    busy(&state);
    let (_, rows, _, _) = state.channel_page(text.channel_id, bob_sid, 0).await;
    let row = rows.iter().find(|r| r.user_id == alice).expect("a row");
    assert!(!row.is_screen_sharing && !row.is_muted, "{row:?}");
    // The control: in a room that is only locked, it is told as ever
    let locked = state
        .create_channel(
            "Locked".into(),
            Some("pw".into()),
            ProximityMode::Off,
            false,
            false,
            alice,
        )
        .await
        .unwrap();
    state
        .join_channel(alice, alice_sid, locked.channel_id, Some("pw"))
        .await
        .unwrap();
    busy(&state);
    let (_, rows, _, _) = state.channel_page(text.channel_id, bob_sid, 0).await;
    let row = rows.iter().find(|r| r.user_id == alice).expect("a row");
    assert!(row.is_screen_sharing && row.is_muted, "{row:?}");
}

#[test]
fn a_pseudonym_is_too_long_to_come_round_again_and_has_a_shape_of_its_own() {
    let name = mint_pseudonym(&HashMap::new());
    assert!(is_pseudonym(&name), "{name}");
    assert_eq!(name.len(), "Guest-".len() + 8, "{name}");
    assert!(is_pseudonym("Guest-1234"), "a ban from before");
    for other in [
        "guest-1234",
        "GUEST-1234",
        "Guest-",
        "Guest-12a4",
        "gus#1234",
    ] {
        assert!(!is_pseudonym(other), "{other}");
    }
}

#[tokio::test]
async fn an_admin_sees_the_real_names() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let (mod_id, mod_sid) = add_user(&state, "moderator");
    make_admin(&state, mod_sid);
    let ch = state
        .create_channel(
            "Ingame".into(),
            None,
            ProximityMode::Off,
            true,
            false,
            alice,
        )
        .await
        .unwrap();
    state
        .join_channel(alice, alice_sid, ch.channel_id, None)
        .await
        .unwrap();
    state
        .join_channel(mod_id, mod_sid, ch.channel_id, None)
        .await
        .unwrap();

    let seen = state.users_in_channel_for(ch.channel_id, mod_sid).await;
    let names: Vec<&str> = seen.iter().map(|u| u.username.as_str()).collect();
    assert!(names.contains(&"alice"), "{names:?}");
    assert_eq!(state.display_name(alice, mod_sid).await, "alice");
}

#[tokio::test]
async fn a_pseudonym_lasts_only_for_the_visit() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let ch = state
        .create_channel(
            "Ingame".into(),
            None,
            ProximityMode::Off,
            true,
            false,
            alice,
        )
        .await
        .unwrap();
    state
        .join_channel(alice, alice_sid, ch.channel_id, None)
        .await
        .unwrap();
    let first = state.display_name(alice, alice_sid).await;

    state.leave_current_channel(alice, alice_sid).await;
    {
        let channels = state.channels.read().await;
        assert!(
            channels[&ch.channel_id].pseudonyms.is_empty(),
            "left behind"
        );
    }
    // Outside an anonymous channel the real name is used again
    assert_eq!(state.display_name(alice, alice_sid).await, "alice");

    state
        .join_channel(alice, alice_sid, ch.channel_id, None)
        .await
        .unwrap();
    let second = state.display_name(alice, alice_sid).await;
    assert!(second.starts_with("Guest-"));
    let _ = first; // a repeat is possible, just unlikely; identity is not the claim
}

#[tokio::test]
async fn what_a_client_asked_to_hear_belongs_to_the_channel_it_asked_in() {
    // The one thing a routed channel tells this server is who each member
    // wants to hear. It has to go when they do — and when the channel stops
    // being routed, or switching it back on would enforce an answer from
    // another day against people who are not the same people any more.
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let ch = state
        .create_channel(
            "Ingame".into(),
            None,
            ProximityMode::Off,
            false,
            false,
            alice,
        )
        .await
        .unwrap();
    state
        .join_channel(alice, alice_sid, ch.channel_id, None)
        .await
        .unwrap();
    let now = tokio::time::Instant::now();

    // Stepping back into the lobby
    state.routing.set_filter(alice_sid, Some(vec![7]));
    state.leave_current_channel(alice, alice_sid).await;
    assert!(
        state
            .routing
            .may_hear(ch.channel_id, alice, alice_sid, 9, now),
        "a filter outlived the channel it was asked in"
    );

    // …and switching the flag off, with the member still standing there
    state
        .join_channel(alice, alice_sid, ch.channel_id, None)
        .await
        .unwrap();
    state.routing.set_filter(alice_sid, Some(vec![7]));
    state
        .set_channel_options(
            ch.channel_id,
            alice,
            ChannelOptions {
                routed: Some(false),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert!(
        state
            .routing
            .may_hear(ch.channel_id, alice, alice_sid, 9, now),
        "a filter outlived the routing it belonged to"
    );
}

#[tokio::test]
async fn an_ordinary_channel_uses_real_names() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, alice)
        .await
        .unwrap();
    state
        .join_channel(alice, alice_sid, ch.channel_id, None)
        .await
        .unwrap();
    assert_eq!(state.display_name(alice, alice_sid).await, "alice");
    assert_eq!(
        state.users_in_channel_for(ch.channel_id, alice_sid).await[0].username,
        "alice"
    );
}

#[tokio::test]
async fn switching_anonymity_on_and_off_swaps_the_names() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, alice)
        .await
        .unwrap();
    state
        .join_channel(alice, alice_sid, ch.channel_id, None)
        .await
        .unwrap();

    let (on, changed) = state
        .set_channel_options(
            ch.channel_id,
            alice,
            ChannelOptions {
                anonymous: Some(true),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert!(on.anonymous);
    assert!(changed.anonymity, "the flip is what makes the names stale");
    assert!(state
        .display_name(alice, alice_sid)
        .await
        .starts_with("Guest-"));

    // Setting it to what it already holds moves nothing, so nobody has to
    // be told and no roster has to be rebuilt.
    let (_, again) = state
        .set_channel_options(
            ch.channel_id,
            alice,
            ChannelOptions {
                anonymous: Some(true),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert!(!again.any && !again.anonymity);

    let (off, changed) = state
        .set_channel_options(
            ch.channel_id,
            alice,
            ChannelOptions {
                anonymous: Some(false),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert!(!off.anonymous);
    assert!(changed.anonymity);
    assert_eq!(state.display_name(alice, alice_sid).await, "alice");
}

#[tokio::test]
async fn set_channel_options_permissions() {
    let state = make_state();
    let (alice, _) = add_user(&state, "alice");
    let (bob, _) = add_user(&state, "bob");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, alice)
        .await
        .unwrap();

    // The creator may, a stranger may not, an admin may
    let (updated, _) = state
        .set_channel_options(
            ch.channel_id,
            alice,
            ChannelOptions {
                hidden: Some(true),
                screen_share: Some(false),
                hide_members: Some(true),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert!(updated.hidden && updated.hide_members && !updated.screen_share);
    assert!(state
        .set_channel_options(
            ch.channel_id,
            bob,
            ChannelOptions {
                hidden: Some(false),
                ..Default::default()
            },
            false
        )
        .await
        .is_err());
    assert!(state
        .set_channel_options(
            ch.channel_id,
            bob,
            ChannelOptions {
                hidden: Some(false),
                ..Default::default()
            },
            true
        )
        .await
        .is_ok());
    // Never the General channel
    assert!(state
        .set_channel_options(
            0,
            alice,
            ChannelOptions {
                hidden: Some(true),
                ..Default::default()
            },
            true
        )
        .await
        .is_err());

    // None leaves an option alone
    let (before, changed) = state
        .set_channel_options(ch.channel_id, alice, ChannelOptions::default(), false)
        .await
        .unwrap();
    assert!(!before.hidden, "hidden was set to false above");
    assert!(before.hide_members, "hide_members must be untouched");
    assert!(!changed.any, "a call that sets nothing changes nothing");
}

/// The server neither stores chat nor deletes it — this is the number a
/// channel tells its members, so all it owes them is a bound and the usual
/// "say nothing when nothing changed".
#[tokio::test]
async fn a_channels_message_timer_is_bounded_and_announced_once() {
    let state = make_state();
    let (alice, _) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, true, alice)
        .await
        .unwrap();
    assert_eq!(ch.message_ttl_secs, 0, "a new channel has no timer");

    let (updated, changed) = state
        .set_channel_options(
            ch.channel_id,
            alice,
            ChannelOptions {
                message_ttl_secs: Some(3600),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert_eq!(updated.message_ttl_secs, 3600);
    assert!(changed.any);

    // Setting the same value again announces nothing: this goes to every
    // session on the server.
    let (_, changed) = state
        .set_channel_options(
            ch.channel_id,
            alice,
            ChannelOptions {
                message_ttl_secs: Some(3600),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert!(!changed.any);

    // A year is "never" dressed up as a setting.
    let (updated, _) = state
        .set_channel_options(
            ch.channel_id,
            alice,
            ChannelOptions {
                message_ttl_secs: Some(u32::MAX),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert_eq!(updated.message_ttl_secs, 30 * 24 * 60 * 60);

    // And it can be switched off again.
    let (updated, changed) = state
        .set_channel_options(
            ch.channel_id,
            alice,
            ChannelOptions {
                message_ttl_secs: Some(0),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert_eq!(updated.message_ttl_secs, 0);
    assert!(changed.any);
}

/// A request that is refused leaves the channel exactly as it was: the
/// error is all its sender is told, so half of it applied would be a
/// change nobody knows about.
#[tokio::test]
async fn a_refused_options_request_changes_nothing() {
    let state = make_state();
    let (alice, _) = add_user(&state, "alice");
    let voice = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, alice)
        .await
        .unwrap();
    let text = state
        .create_channel("news".into(), None, ProximityMode::Off, false, true, alice)
        .await
        .unwrap();
    let hidden_of = |id: ChannelId| {
        let state = &state;
        async move { state.channels.read().await[&id].info.hidden }
    };

    // A voice room has no posts of its own to reserve for its managers
    let err = state
        .set_channel_options(
            voice.channel_id,
            alice,
            ChannelOptions {
                hidden: Some(true),
                announce: Some(true),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("text channel"), "{err}");
    assert!(
        !hidden_of(voice.channel_id).await,
        "hidden was applied before the refusal"
    );

    // The text channel's old refusal used to come after the rest had moved
    assert!(state
        .set_channel_options(
            text.channel_id,
            alice,
            ChannelOptions {
                hidden: Some(true),
                anonymous: Some(true),
                ..Default::default()
            },
            false
        )
        .await
        .is_err());
    assert!(
        !hidden_of(text.channel_id).await,
        "hidden was applied before the refusal"
    );

    assert!(state
        .set_channel_options(
            text.channel_id,
            alice,
            ChannelOptions {
                hidden: Some(true),
                slow_mode_secs: Some(MAX_SLOW_MODE_SECS + 1),
                ..Default::default()
            },
            false
        )
        .await
        .is_err());
    assert!(
        !hidden_of(text.channel_id).await,
        "hidden was applied before the refusal"
    );

    // What does apply, applies — and says so once
    let (updated, changed) = state
        .set_channel_options(
            text.channel_id,
            alice,
            ChannelOptions {
                announce: Some(true),
                slow_mode_secs: Some(30),
                nsfw: Some(true),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert!(updated.announce && updated.nsfw && updated.slow_mode_secs == 30);
    assert!(changed.any);
    let (_, changed) = state
        .set_channel_options(
            text.channel_id,
            alice,
            ChannelOptions {
                announce: Some(true),
                slow_mode_secs: Some(30),
                nsfw: Some(true),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert!(!changed.any);
    let (updated, _) = state
        .set_channel_options(
            voice.channel_id,
            alice,
            ChannelOptions {
                nsfw: Some(true),
                slow_mode_secs: Some(5),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert!(
        updated.nsfw && updated.slow_mode_secs == 5,
        "a voice room's chat can be paced and marked 18+"
    );
}

#[test]
fn slow_mode_wait_counts_from_the_last_post_with_a_little_grace() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
    assert_eq!(
        slow_mode_wait(None, at(0), 30),
        None,
        "a first post is never held back"
    );
    assert_eq!(slow_mode_wait(Some(t0), at(5_000), 0), None, "0 is off");
    assert_eq!(slow_mode_wait(Some(t0), at(0), 30), Some(30));
    assert_eq!(slow_mode_wait(Some(t0), at(10_000), 30), Some(20));
    // Half a second short is network jitter, not impatience
    assert_eq!(slow_mode_wait(Some(t0), at(29_500), 30), None);
    assert_eq!(slow_mode_wait(Some(t0), at(29_400), 30), Some(1));
    assert_eq!(slow_mode_wait(Some(t0), at(31_000), 30), None);
}

#[tokio::test]
async fn screen_sharing_can_be_switched_off_per_channel() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let ch = state
        .create_channel(
            "Ingame".into(),
            None,
            ProximityMode::Off,
            false,
            false,
            alice,
        )
        .await
        .unwrap();
    state
        .join_channel(alice, alice_sid, ch.channel_id, None)
        .await
        .unwrap();
    state
        .set_channel_options(
            ch.channel_id,
            alice,
            ChannelOptions {
                screen_share: Some(false),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();

    let err = state
        .start_screen_share(alice, alice_sid, ch.channel_id, VideoCodec::H264, 1080)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("off in this channel"), "{err}");
    // The refusal must not leave the session marked as sharing: that flag
    // is only cleared on stop, so they could never share again
    assert!(!state.sessions.get(&alice_sid).unwrap().is_screen_sharing);

    // Switched back on, sharing works
    state
        .set_channel_options(
            ch.channel_id,
            alice,
            ChannelOptions {
                screen_share: Some(true),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert!(state
        .start_screen_share(alice, alice_sid, ch.channel_id, VideoCodec::H264, 1080)
        .await
        .is_ok());
}

#[tokio::test]
async fn switching_sharing_off_leaves_a_running_share_to_be_stopped() {
    // The option flip does not itself end the share; session.rs stops the
    // sharers it finds here, so the list must still be readable.
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, alice)
        .await
        .unwrap();
    state
        .join_channel(alice, alice_sid, ch.channel_id, None)
        .await
        .unwrap();
    state
        .start_screen_share(alice, alice_sid, ch.channel_id, VideoCodec::H264, 1080)
        .await
        .unwrap();

    state
        .set_channel_options(
            ch.channel_id,
            alice,
            ChannelOptions {
                screen_share: Some(false),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let sharers: Vec<UserId> = {
        let channels = state.channels.read().await;
        channels[&ch.channel_id]
            .screen_shares
            .values()
            .map(|s| s.sharer_user_id)
            .collect()
    };
    assert_eq!(
        sharers,
        vec![alice],
        "the running share must still be findable"
    );
}

#[tokio::test]
async fn a_hide_members_channel_shows_nobody_to_outsiders() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let (bob, _) = add_user(&state, "bob");
    let ch = state
        .create_channel(
            "Ingame".into(),
            None,
            ProximityMode::Off,
            false,
            false,
            alice,
        )
        .await
        .unwrap();
    state
        .join_channel(alice, alice_sid, ch.channel_id, None)
        .await
        .unwrap();
    state
        .set_channel_options(
            ch.channel_id,
            alice,
            ChannelOptions {
                hide_members: Some(true),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();

    // The preview a non-member asks for is refused, password or not
    assert!(!state.is_channel_public_or_member(ch.channel_id, bob).await);
    // A member still sees the channel, since the keys are per member
    assert!(
        state
            .is_channel_public_or_member(ch.channel_id, alice)
            .await
    );
}

#[tokio::test]
async fn persistent_channels_carry_their_options() {
    let state = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        vec![ChannelEntry {
            name: "Ingame".into(),
            proximity: ProximityMode::ThreeD,
            hidden: true,
            anonymous: true,
            screen_share: false,
            hide_members: true,
            ..Default::default()
        }],
        "t".into(),
    );
    let info = &state.channels.read().await[&1].info;
    assert!(info.hidden && info.anonymous && info.hide_members);
    assert!(!info.screen_share);
    assert_eq!(info.proximity, ProximityMode::ThreeD);
}

/// H1-05: a password an admin sets at runtime on a channel from
/// channels.json lets in whoever types it.
#[tokio::test]
async fn a_runtime_password_on_a_persistent_channel_admits() {
    let state = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        vec![ChannelEntry {
            name: "Lounge".into(),
            ..Default::default()
        }],
        "t".into(),
    );
    let (bob, _) = add_user(&state, "bob");
    assert!(state
        .set_channel_password(1, bob, Some("pw".into()), true)
        .await
        .unwrap()
        .is_some());
    assert!(state.channels.read().await[&1]
        .password
        .as_ref()
        .unwrap()
        .starts_with("$argon2id$"));
    let right = state.channel_password_attempt(1, bob, Some("pw")).await;
    let wrong = state.channel_password_attempt(1, bob, Some("nope")).await;
    let channels = state.channels.read().await;
    assert!(check_admission(
        &channels[&1],
        bob,
        right.as_deref().map(|p| p.as_str()),
        true,
        0
    )
    .is_ok());
    assert!(check_admission(
        &channels[&1],
        bob,
        wrong.as_deref().map(|p| p.as_str()),
        true,
        0
    )
    .is_err());
    assert!(
        check_admission(&channels[&1], bob, Some("pw"), true, 0).is_err(),
        "only an attempt checked against the hash gets in"
    );
}

/// Outside its gate a channel is not there, so working out a hash for it would tell it from
/// one that is not there by how long the answer takes. Both turns taken: whatever waits for
/// a turn cannot finish.
#[tokio::test]
async fn outside_a_gate_no_password_is_hashed() {
    let state = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        vec![ChannelEntry {
            name: "Lounge".into(),
            ..Default::default()
        }],
        "t".into(),
    );
    let (bob, _) = add_user(&state, "bob");
    assert!(state
        .set_channel_password(1, bob, Some("pw".into()), true)
        .await
        .unwrap()
        .is_some());
    let _turns = state.password_turns.all.acquire_many(2).await.unwrap();
    let wait = std::time::Duration::from_millis(200);
    assert!(
        tokio::time::timeout(wait, state.channel_password_attempt(1, bob, Some("pw")))
            .await
            .is_err(),
        "the control: with no gate it waits for its turn"
    );
    state
        .channels
        .write()
        .await
        .get_mut(&1)
        .unwrap()
        .gate
        .groups = vec!["crew".into()];
    let attempt = tokio::time::timeout(wait, state.channel_password_attempt(1, bob, Some("pw")))
        .await
        .expect("nothing to wait for");
    let channels = state.channels.read().await;
    assert!(
        check_admission(
            &channels[&1],
            bob,
            attempt.as_deref().map(|p| p.as_str()),
            true,
            0
        )
        .is_err(),
        "what comes back matches nothing, should a grant land in between"
    );
}

#[tokio::test]
async fn persistent_channel_proximity_is_admin_only() {
    let state = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        vec![ChannelEntry {
            name: "Ingame".into(),
            description: String::new(),
            password: None,
            password_hash: None,
            max_users: 0,
            proximity: ProximityMode::Off,
            ..Default::default()
        }],
        "t".into(),
    );
    let (uid, _) = add_user(&state, "alice");
    // created_by is None on persistent channels, so only an admin passes
    assert!(state
        .set_channel_proximity(1, uid, ProximityMode::TwoD, false)
        .await
        .is_err());
    assert!(state
        .set_channel_proximity(1, uid, ProximityMode::TwoD, true)
        .await
        .is_ok());
}

#[tokio::test]
async fn create_channel_duplicate_name_fails() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    state
        .create_channel("Dup".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    let err = state
        .create_channel("Dup".into(), None, ProximityMode::Off, false, false, uid)
        .await;
    assert!(err.unwrap_err().to_string().contains("already exists"));
}

#[tokio::test]
async fn delete_channel_general_fails() {
    let state = make_state();
    let err = state.delete_channel(0).await;
    assert!(err.unwrap_err().to_string().contains("General"));
}

#[tokio::test]
async fn delete_channel_empty_succeeds() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let ch = state
        .create_channel(
            "ToDelete".into(),
            None,
            ProximityMode::Off,
            false,
            false,
            uid,
        )
        .await
        .unwrap();
    assert!(state.delete_channel(ch.channel_id).await.is_ok());
    let channels = state.channels.read().await;
    assert!(!channels.contains_key(&ch.channel_id));
}

// ── Text channels ──────────────────────────────────────────────────

#[tokio::test]
async fn text_channel_join_is_a_subscription_not_a_move() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let voice = state
        .create_channel(
            "Voice".into(),
            None,
            ProximityMode::Off,
            false,
            false,
            alice,
        )
        .await
        .unwrap();
    let text = state
        .create_channel(
            "Lounge".into(),
            None,
            ProximityMode::Off,
            false,
            true,
            alice,
        )
        .await
        .unwrap();
    assert!(text.text);
    // A text channel has no voice, so nothing to share or place there
    assert!(!text.screen_share);

    state
        .join_channel(alice, alice_sid, voice.channel_id, None)
        .await
        .unwrap();
    assert!(state
        .join_text_channel(alice, text.channel_id, None)
        .await
        .unwrap());

    // Still standing in the voice channel, and in both channels' members
    assert_eq!(
        state.sessions.get(&alice_sid).unwrap().channel_id,
        voice.channel_id
    );
    assert!(state.is_member(voice.channel_id, alice).await);
    assert!(state.is_member(text.channel_id, alice).await);

    // Joining again is a no-op rather than an error
    assert!(!state
        .join_text_channel(alice, text.channel_id, None)
        .await
        .unwrap());

    // Moving to another voice channel keeps the subscription
    state.leave_current_channel(alice, alice_sid).await;
    state.join_channel(alice, alice_sid, 0, None).await.unwrap();
    assert!(state.is_member(text.channel_id, alice).await);

    assert_eq!(
        state.leave_text_channel(alice, text.channel_id).await,
        Some(0)
    );
    assert!(!state.is_member(text.channel_id, alice).await);
    // Leaving twice says so rather than reporting an empty channel again
    assert_eq!(state.leave_text_channel(alice, text.channel_id).await, None);
}

/// There is no per-user ceiling on text subscriptions, and there must not
/// be one: a server decides how many conversations it runs, and a client
/// that is refused the seventeenth gets a channel that silently never
/// opens. What the cap used to protect — one session creating channels and
/// subscribing to all of them so none ever emptied and expired — is
/// answered where the problem is, by a channel starting its delete timer
/// when it is created (`handle_create_channel`).
#[tokio::test]
async fn one_user_can_hold_every_text_channel_on_the_server() {
    let state = make_state();
    let (alice, _) = add_user(&state, "alice");

    let mut channels = Vec::new();
    for i in 0..state.settings.max_channels {
        channels.push(
            state
                .create_channel(
                    format!("text-{i}"),
                    None,
                    ProximityMode::Off,
                    false,
                    true,
                    alice,
                )
                .await
                .unwrap(),
        );
    }

    for ch in &channels {
        assert!(
            state
                .join_text_channel(alice, ch.channel_id, None)
                .await
                .unwrap(),
            "a text channel this server has was refused to the user"
        );
    }
    for ch in &channels {
        assert!(state.is_member(ch.channel_id, alice).await);
    }

    // And every budget sized from the channel count can pay for having
    // done it — the joins above are the ones an auto-joining connect makes.
    let mut session = state.sessions.get_mut(&alice).unwrap();
    for _ in 0..channels.len() {
        assert!(session.join_rate.try_consume(), "the join budget ran out");
        assert!(
            session.may_relay_key_to(2),
            "the key-relay budget for one peer ran out"
        );
    }
    for _ in 0..channels.len() * voipc_crypto::HISTORY_SOURCES {
        assert!(
            session.history_request_rate.try_consume(),
            "the history budget ran out"
        );
    }
}

/// Refilled limiters (a departed user's among them) are pruned as the map grows, live
/// ones never, and a map of live ones is not walked again at the next target.
#[test]
fn the_key_relay_map_prunes_refilled_limiters_only() {
    let state = make_state();
    let (alice, _) = add_user(&state, "alice");
    let mut s = state.sessions.get_mut(&alice).unwrap();
    s.key_relay_burst = 1.0;
    for target in 0..KEY_RELAY_PRUNE_AT as UserId {
        assert!(s.may_relay_key_to(target + 10));
    }
    // All spent: the next target finds nothing to prune, and the next prune waits
    assert!(s.may_relay_key_to(1));
    assert_eq!(s.key_relay_rate.len(), KEY_RELAY_PRUNE_AT + 1);
    assert_eq!(s.key_relay_prune_at, 2 * KEY_RELAY_PRUNE_AT);
    assert!(!s.may_relay_key_to(10), "a spent limiter is still there");
    // A second refills one token at KEY_RELAY_REFILL 2/s
    std::thread::sleep(std::time::Duration::from_millis(600));
    s.key_relay_prune_at = KEY_RELAY_PRUNE_AT;
    assert!(s.may_relay_key_to(2));
    assert_eq!(s.key_relay_rate.len(), 1, "every refilled one went");
    assert_eq!(s.key_relay_prune_at, KEY_RELAY_PRUNE_AT);
}

#[tokio::test]
async fn leave_text_channel_refuses_a_voice_channel() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let voice = state
        .create_channel(
            "Voice".into(),
            None,
            ProximityMode::Off,
            false,
            false,
            alice,
        )
        .await
        .unwrap();
    state
        .join_channel(alice, alice_sid, voice.channel_id, None)
        .await
        .unwrap();
    assert_eq!(
        state.leave_text_channel(alice, voice.channel_id).await,
        None
    );
    assert!(state.is_member(voice.channel_id, alice).await);
}

#[tokio::test]
async fn disconnect_drops_every_text_subscription() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let (bob, _) = add_user(&state, "bob");
    let one = state
        .create_channel("One".into(), None, ProximityMode::Off, false, true, alice)
        .await
        .unwrap();
    let two = state
        .create_channel("Two".into(), None, ProximityMode::Off, false, true, alice)
        .await
        .unwrap();
    state
        .join_text_channel(alice, one.channel_id, None)
        .await
        .unwrap();
    state
        .join_text_channel(alice, two.channel_id, None)
        .await
        .unwrap();
    state
        .join_text_channel(bob, one.channel_id, None)
        .await
        .unwrap();

    let mut left = state.leave_all_text_channels(alice).await;
    left.sort_unstable();
    // One still has bob in it, two is now empty
    assert_eq!(left, vec![(one.channel_id, 1), (two.channel_id, 0)]);
    state.remove_session(alice_sid).await;
    assert!(!state.is_member(one.channel_id, alice).await);
    assert!(state.is_member(one.channel_id, bob).await);
}

#[tokio::test]
async fn text_channel_password_is_checked() {
    let state = make_state();
    let (alice, _) = add_user(&state, "alice");
    let ch = state
        .create_channel(
            "Secret".into(),
            Some("pw".into()),
            ProximityMode::Off,
            false,
            true,
            alice,
        )
        .await
        .unwrap();
    assert!(state
        .join_text_channel(alice, ch.channel_id, None)
        .await
        .is_err());
    assert!(state
        .join_text_channel(alice, ch.channel_id, Some("wrong"))
        .await
        .is_err());
    assert!(state
        .join_text_channel(alice, ch.channel_id, Some("pw"))
        .await
        .unwrap());
}

#[tokio::test]
async fn pseudonym_belongs_to_the_channel_it_was_minted_in() {
    // A user in an anonymous voice channel and an ordinary one must not
    // carry the pseudonym into the ordinary one.
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let (bob, bob_sid) = add_user(&state, "bob");
    let plain = state
        .create_channel(
            "Voice".into(),
            None,
            ProximityMode::Off,
            false,
            false,
            alice,
        )
        .await
        .unwrap();
    let anon = state
        .create_channel("Anon".into(), None, ProximityMode::Off, true, false, alice)
        .await
        .unwrap();
    state
        .join_channel(alice, alice_sid, plain.channel_id, None)
        .await
        .unwrap();
    state
        .join_channel(bob, bob_sid, anon.channel_id, None)
        .await
        .unwrap();

    let (real, alias) = state.names_of_in(plain.channel_id, alice).await;
    assert_eq!(real, "alice");
    assert!(
        alias.is_none(),
        "an ordinary channel must not borrow a pseudonym"
    );

    let (_, alias) = state.names_of_in(anon.channel_id, bob).await;
    assert!(alias.is_some_and(|a| a.starts_with("Guest-")));
}

#[tokio::test]
async fn a_text_channel_cannot_be_anonymous() {
    let state = make_state();
    let (alice, _) = add_user(&state, "alice");
    let err = state
        .create_channel(
            "Secrets".into(),
            None,
            ProximityMode::Off,
            true,
            true,
            alice,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("anonymous"), "{err}");

    // ...nor become one later
    let ch = state
        .create_channel(
            "Lounge".into(),
            None,
            ProximityMode::Off,
            false,
            true,
            alice,
        )
        .await
        .unwrap();
    let err = state
        .set_channel_options(
            ch.channel_id,
            alice,
            ChannelOptions {
                anonymous: Some(true),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("anonymous"), "{err}");
}

/// A text channel's roster names that channel, not the voice room each
/// member happens to be standing in.
#[tokio::test]
async fn text_roster_carries_the_text_channel_id() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let voice = state
        .create_channel(
            "Voice".into(),
            None,
            ProximityMode::Off,
            false,
            false,
            alice,
        )
        .await
        .unwrap();
    let text = state
        .create_channel(
            "Lounge".into(),
            None,
            ProximityMode::Off,
            false,
            true,
            alice,
        )
        .await
        .unwrap();
    state
        .join_channel(alice, alice_sid, voice.channel_id, None)
        .await
        .unwrap();
    state
        .join_text_channel(alice, text.channel_id, None)
        .await
        .unwrap();

    let roster = state.users_in_channel_for(text.channel_id, alice_sid).await;
    assert_eq!(roster.len(), 1);
    assert_eq!(roster[0].channel_id, text.channel_id);
    // ...and the voice room still lists itself
    let roster = state
        .users_in_channel_for(voice.channel_id, alice_sid)
        .await;
    assert_eq!(roster[0].channel_id, voice.channel_id);
}

// ── Permission-gated operations ────────────────────────────────────

#[tokio::test]
async fn set_password_by_creator() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    let updated = state
        .set_channel_password(ch.channel_id, uid, Some("pw".into()), false)
        .await
        .unwrap();
    assert!(updated.unwrap().has_password);
    // ...and setting the same password again announces nothing
    assert!(state
        .set_channel_password(ch.channel_id, uid, Some("pw".into()), false)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn set_password_non_creator_fails() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    let (uid2, _) = add_user(&state, "bob");
    let err = state
        .set_channel_password(ch.channel_id, uid2, Some("hack".into()), false)
        .await;
    assert!(err.unwrap_err().to_string().contains("creator"));
}

#[tokio::test]
async fn set_password_general_fails() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let err = state
        .set_channel_password(0, uid, Some("pw".into()), false)
        .await;
    assert!(err.unwrap_err().to_string().contains("General"));
}

#[tokio::test]
async fn kick_user_by_creator() {
    let state = make_state();
    let (uid, sid) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    state
        .join_channel(uid, sid, ch.channel_id, None)
        .await
        .unwrap();
    let (uid2, sid2) = add_user(&state, "bob");
    state
        .join_channel(uid2, sid2, ch.channel_id, None)
        .await
        .unwrap();
    let (kicked_sid, remaining, moved) = state
        .kick_user(ch.channel_id, uid, uid2, false, false)
        .await
        .unwrap();
    assert_eq!(kicked_sid, sid2);
    assert_eq!(remaining, 1);
    assert!(moved);
}

/// The voice rooms (not text subscriptions) whose member set holds `uid`.
async fn voice_rooms_of(state: &ServerState, uid: UserId) -> Vec<ChannelId> {
    let channels = state.channels.read().await;
    let mut rooms: Vec<ChannelId> = channels
        .values()
        .filter(|c| !c.info.text && c.members.contains(&uid))
        .map(|c| c.info.channel_id)
        .collect();
    rooms.sort();
    rooms
}

// S-002: a kick racing the target's own join. The join's leave read the
// room before the kick took the lock, so it found nothing to leave; the
// target must still end in exactly one voice room, the one it asked for.
#[tokio::test]
async fn a_kick_racing_the_targets_own_join_leaves_one_voice_room() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let (bob, bob_sid) = add_user(&state, "bob");
    let x = state
        .create_channel("X".into(), None, ProximityMode::Off, false, false, alice)
        .await
        .unwrap();
    let y = state
        .create_channel("Y".into(), None, ProximityMode::Off, false, false, alice)
        .await
        .unwrap();
    for (uid, sid) in [(alice, alice_sid), (bob, bob_sid)] {
        state
            .join_channel(uid, sid, x.channel_id, None)
            .await
            .unwrap();
    }

    let (_, _, moved) = state
        .kick_user(x.channel_id, alice, bob, false, false)
        .await
        .unwrap();
    assert!(moved);
    // Moved under the kick's own lock, not by a later step of the handler
    assert_eq!(voice_rooms_of(&state, bob).await, vec![0]);
    assert_eq!(state.sessions.get(&bob_sid).unwrap().channel_id, 0);

    // Bob's join, whose leave ran against X and found nothing
    state
        .join_channel(bob, bob_sid, y.channel_id, None)
        .await
        .unwrap();
    assert_eq!(voice_rooms_of(&state, bob).await, vec![y.channel_id]);
    assert_eq!(
        state.sessions.get(&bob_sid).unwrap().channel_id,
        y.channel_id
    );

    // And the other way round: once bob has left X, a kick from X is
    // refused and moves nobody
    let err = state
        .kick_user(x.channel_id, alice, bob, false, false)
        .await;
    assert!(err.is_err());
    assert_eq!(voice_rooms_of(&state, bob).await, vec![y.channel_id]);
}

// S-002: a join that lands after the session's cleanup would leave an id
// that nothing ever removes.
#[tokio::test]
async fn a_join_after_the_session_has_gone_is_refused() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let x = state
        .create_channel("X".into(), None, ProximityMode::Off, false, false, alice)
        .await
        .unwrap();
    state.remove_session(alice_sid).await.unwrap();
    assert!(state
        .join_channel(alice, alice_sid, x.channel_id, None)
        .await
        .is_err());
    assert!(voice_rooms_of(&state, alice).await.is_empty());
}

#[tokio::test]
async fn kick_self_fails() {
    let state = make_state();
    let (uid, sid) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    state
        .join_channel(uid, sid, ch.channel_id, None)
        .await
        .unwrap();
    let err = state.kick_user(ch.channel_id, uid, uid, false, false).await;
    assert!(err.unwrap_err().to_string().contains("yourself"));
}

#[tokio::test]
async fn kick_non_creator_fails() {
    let state = make_state();
    let (uid, sid) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    state
        .join_channel(uid, sid, ch.channel_id, None)
        .await
        .unwrap();
    let (uid2, sid2) = add_user(&state, "bob");
    state
        .join_channel(uid2, sid2, ch.channel_id, None)
        .await
        .unwrap();
    let err = state
        .kick_user(ch.channel_id, uid2, uid, false, false)
        .await;
    assert!(err.unwrap_err().to_string().contains("creator"));
}

#[tokio::test]
async fn add_invite_succeeds() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    let (uid2, _) = add_user(&state, "bob");
    let (ch_name, inviter) = state
        .add_invite(ch.channel_id, uid, uid2, false)
        .await
        .unwrap();
    assert_eq!(ch_name, "Room");
    assert_eq!(inviter, "alice");
    let channels = state.channels.read().await;
    assert!(channels
        .get(&ch.channel_id)
        .unwrap()
        .invited_users
        .contains(&uid2));
}

#[tokio::test]
async fn add_invite_limit() {
    let state = make_state();
    let (uid, _) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    for i in 0..50 {
        let (target, _) = add_user(&state, &format!("user{i}"));
        state
            .add_invite(ch.channel_id, uid, target, false)
            .await
            .unwrap();
    }
    let (target, _) = add_user(&state, "overflow");
    let err = state.add_invite(ch.channel_id, uid, target, false).await;
    assert!(err.unwrap_err().to_string().contains("full"));
}

#[tokio::test]
async fn a_summon_goes_with_its_invite() {
    let state = make_state();
    let (alice, _) = add_user(&state, "alice");
    let (mod_id, mod_sid) = add_user(&state, "mod");
    let (bob, bob_sid) = add_user(&state, "bob");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, alice)
        .await
        .unwrap()
        .channel_id;
    state.join_channel(mod_id, mod_sid, ch, None).await.unwrap();
    let summoned = || async { state.channels.read().await[&ch].summons.get(&bob).copied() };
    let summon = || state.add_invite(ch, mod_id, bob, true);

    summon().await.unwrap();
    assert_eq!(summoned().await, Some(mod_id));
    assert!(state.remove_invite(ch, bob).await);
    assert_eq!(summoned().await, None, "declined");

    // A creator's invite after it takes the answer back
    summon().await.unwrap();
    state.add_invite(ch, alice, bob, false).await.unwrap();
    assert_eq!(summoned().await, None, "the creator asked last");

    summon().await.unwrap();
    state.join_channel(bob, bob_sid, ch, None).await.unwrap();
    assert_eq!(summoned().await, None, "joined");
    state.leave_current_channel(bob, bob_sid).await;

    summon().await.unwrap();
    state.remove_session(bob_sid).await;
    assert_eq!(summoned().await, None, "gone");
    assert!(state.channels.read().await[&ch].invited_users.is_empty());
}

#[tokio::test]
async fn a_summon_needs_someone_there_to_answer_it() {
    let state = make_state();
    let (alice, _) = add_user(&state, "alice");
    let (mod_id, mod_sid) = add_user(&state, "mod");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, alice)
        .await
        .unwrap()
        .channel_id;
    state.join_channel(mod_id, mod_sid, ch, None).await.unwrap();
    let err = state.add_invite(ch, mod_id, 4242, true).await.unwrap_err();
    assert!(err.to_string().contains("cannot join"), "{err}");
    assert!(state.channels.read().await[&ch].invited_users.is_empty());

    // A creator asks about nobody as before: this must not say who is online
    assert!(state.add_invite(ch, alice, 4242, false).await.is_ok());
}

// ── Screen share ───────────────────────────────────────────────────

#[tokio::test]
async fn start_screen_share() {
    let state = make_state();
    let (uid, sid) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    state
        .join_channel(uid, sid, ch.channel_id, None)
        .await
        .unwrap();
    let others = state
        .start_screen_share(uid, sid, ch.channel_id, VideoCodec::H264, 1080)
        .await
        .unwrap();
    assert!(others.is_empty());
    assert!(state.sessions.get(&sid).unwrap().is_screen_sharing);
    let channels = state.channels.read().await;
    assert!(channels
        .get(&ch.channel_id)
        .unwrap()
        .screen_shares
        .contains_key(&uid));
}

/// `[media]`: a share holds `share_viewers`, and the relay sends what `video_egress_mbit`
/// allows, counted at each share's resolution; watching again is never refused.
#[tokio::test]
async fn a_full_share_or_a_full_relay_refuses_the_next_viewer() {
    let state = ServerState::new(
        &ServerConfig {
            media: crate::config::MediaConfig {
                share_viewers: 2,
                video_egress_mbit: 10,
                voice_room: 0,
                ..Default::default()
            },
            ..ServerConfig::default()
        },
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    let people: Vec<_> = ["alice", "bob", "cat", "dan"]
        .iter()
        .map(|n| add_user(&state, n))
        .collect();
    let (alice, asid) = people[0];
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, alice)
        .await
        .unwrap();
    for &(uid, sid) in &people {
        state
            .join_channel(uid, sid, ch.channel_id, None)
            .await
            .unwrap();
    }
    state
        .start_screen_share(alice, asid, ch.channel_id, VideoCodec::H264, 1080)
        .await
        .unwrap();
    let watch = |(uid, sid): (UserId, SessionId)| {
        let state = &state;
        async move {
            state
                .watch_screen_share(uid, sid, alice, ch.channel_id)
                .await
        }
    };
    watch(people[1]).await.unwrap();
    watch(people[1]).await.unwrap();
    // 7.5 Mbit/s sent, 7.5 more is past 10
    let err = watch(people[2]).await.unwrap_err();
    assert_eq!(err.to_string(), VIDEO_FULL);

    let roomy = ServerState::new(
        &ServerConfig {
            media: crate::config::MediaConfig {
                share_viewers: 1,
                video_egress_mbit: 1000,
                voice_room: 0,
                ..Default::default()
            },
            ..ServerConfig::default()
        },
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    let (a, a_sid) = add_user(&roomy, "alice");
    let (b, b_sid) = add_user(&roomy, "bob");
    let (c, c_sid) = add_user(&roomy, "cat");
    let ch = roomy
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, a)
        .await
        .unwrap();
    for (uid, sid) in [(a, a_sid), (b, b_sid), (c, c_sid)] {
        roomy
            .join_channel(uid, sid, ch.channel_id, None)
            .await
            .unwrap();
    }
    roomy
        .start_screen_share(a, a_sid, ch.channel_id, VideoCodec::H264, 480)
        .await
        .unwrap();
    roomy
        .watch_screen_share(b, b_sid, a, ch.channel_id)
        .await
        .unwrap();
    let err = roomy
        .watch_screen_share(c, c_sid, a, ch.channel_id)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), SHARE_FULL);
}

/// A voice room that names no limit takes `[media] voice_room`; a text channel, a routed
/// room and one with its own limit do not.
#[tokio::test]
async fn a_voice_room_without_a_limit_takes_the_relays() {
    let state = ServerState::new(
        &ServerConfig {
            media: crate::config::MediaConfig {
                voice_room: 2,
                ..Default::default()
            },
            ..ServerConfig::default()
        },
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    let people: Vec<_> = ["a", "b", "c"]
        .iter()
        .map(|n| add_user(&state, n))
        .collect();
    let (a, _) = people[0];
    let room = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, a)
        .await
        .unwrap();
    let text = state
        .create_channel("Text".into(), None, ProximityMode::Off, false, true, a)
        .await
        .unwrap();
    for &(uid, sid) in &people[..2] {
        state
            .join_channel(uid, sid, room.channel_id, None)
            .await
            .unwrap();
    }
    let (c, c_sid) = people[2];
    let err = state
        .join_channel(c, c_sid, room.channel_id, None)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "channel is full");
    for &(uid, _) in &people {
        assert!(state
            .join_text_channel(uid, text.channel_id, None)
            .await
            .unwrap());
    }
    state
        .channels
        .write()
        .await
        .get_mut(&room.channel_id)
        .unwrap()
        .info
        .routed = true;
    state
        .join_channel(c, c_sid, room.channel_id, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn start_screen_share_general_fails() {
    let state = make_state();
    let (uid, sid) = add_user(&state, "alice");
    let err = state
        .start_screen_share(uid, sid, 0, VideoCodec::H264, 1080)
        .await;
    assert!(err.unwrap_err().to_string().contains("General"));
}

/// A kick may come between a session's word for its room and the lock, and its cleanup be done:
/// a share or a watch made after it would have nobody to end it.
#[tokio::test]
async fn whoever_was_put_out_of_a_room_neither_shares_nor_watches_there() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let (bob, bob_sid) = add_user(&state, "bob");
    let room = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, alice)
        .await
        .unwrap()
        .channel_id;
    for (u, s) in [(alice, alice_sid), (bob, bob_sid)] {
        state.join_channel(u, s, room, None).await.unwrap();
    }
    state
        .start_screen_share(alice, alice_sid, room, VideoCodec::H264, 1080)
        .await
        .unwrap();
    state
        .kick_user(room, alice, bob, false, false)
        .await
        .unwrap();

    let watched = state.watch_screen_share(bob, bob_sid, alice, room).await;
    assert_eq!(
        watched.unwrap_err().to_string(),
        "you are not in this channel"
    );
    let shared = state
        .start_screen_share(bob, bob_sid, room, VideoCodec::H264, 1080)
        .await;
    assert_eq!(
        shared.unwrap_err().to_string(),
        "you are not in this channel"
    );
    let session = state.sessions.get(&bob_sid).unwrap();
    assert!(!session.is_screen_sharing && session.watching_screenshare.is_none());
    drop(session);
    assert!(!state.share_fans.contains_key(&bob));
    let channels = state.channels.read().await;
    assert!(channels[&room].screen_shares[&alice].viewers.is_empty());
}

#[tokio::test]
async fn stop_screen_share_clears_state() {
    let state = make_state();
    let (uid, sid) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    state
        .join_channel(uid, sid, ch.channel_id, None)
        .await
        .unwrap();
    state
        .start_screen_share(uid, sid, ch.channel_id, VideoCodec::H264, 1080)
        .await
        .unwrap();
    state
        .stop_screen_share(uid, sid, ch.channel_id)
        .await
        .unwrap();
    assert!(!state.sessions.get(&sid).unwrap().is_screen_sharing);
    let channels = state.channels.read().await;
    assert!(!channels
        .get(&ch.channel_id)
        .unwrap()
        .screen_shares
        .contains_key(&uid));
}

#[tokio::test]
async fn watch_screen_share_adds_viewer() {
    let state = make_state();
    let (uid, sid) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    state
        .join_channel(uid, sid, ch.channel_id, None)
        .await
        .unwrap();
    state
        .start_screen_share(uid, sid, ch.channel_id, VideoCodec::H265, 1080)
        .await
        .unwrap();
    let (uid2, sid2) = add_user(&state, "bob");
    state
        .join_channel(uid2, sid2, ch.channel_id, None)
        .await
        .unwrap();
    let watched = state
        .watch_screen_share(uid2, sid2, uid, ch.channel_id)
        .await
        .unwrap();
    assert_eq!(watched.sharer_sid, sid);
    assert!(watched.first_viewer, "bob is its first viewer");
    assert!(watched.edge.is_none(), "no pool, no edge");
    // The viewer is told what the sharer encodes with
    assert_eq!(watched.codec, VideoCodec::H265);
}

#[tokio::test]
async fn watching_a_non_sharer_keeps_the_current_watch() {
    let state = make_state();
    let (alice, alice_sid) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, alice)
        .await
        .unwrap();
    let (bob, bob_sid) = add_user(&state, "bob");
    let (carol, carol_sid) = add_user(&state, "carol");
    for (uid, sid) in [(alice, alice_sid), (bob, bob_sid), (carol, carol_sid)] {
        state
            .join_channel(uid, sid, ch.channel_id, None)
            .await
            .unwrap();
    }
    state
        .start_screen_share(alice, alice_sid, ch.channel_id, VideoCodec::H264, 1080)
        .await
        .unwrap();
    state
        .watch_screen_share(bob, bob_sid, alice, ch.channel_id)
        .await
        .unwrap();

    // Carol is not sharing: refused, and Bob is still watching Alice
    let err = state
        .watch_screen_share(bob, bob_sid, carol, ch.channel_id)
        .await;
    assert!(err.unwrap_err().to_string().contains("not screen sharing"));
    assert_eq!(
        state.sessions.get(&bob_sid).unwrap().watching_screenshare,
        Some(alice)
    );
    let channels = state.channels.read().await;
    let share = &channels.get(&ch.channel_id).unwrap().screen_shares[&alice];
    assert!(share.viewers.contains(&bob));
}

#[tokio::test]
async fn cleanup_screen_shares_for_user() {
    let state = make_state();
    let (uid, sid) = add_user(&state, "alice");
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, uid)
        .await
        .unwrap();
    state
        .join_channel(uid, sid, ch.channel_id, None)
        .await
        .unwrap();
    state
        .start_screen_share(uid, sid, ch.channel_id, VideoCodec::H264, 1080)
        .await
        .unwrap();
    let (uid2, sid2) = add_user(&state, "bob");
    state
        .join_channel(uid2, sid2, ch.channel_id, None)
        .await
        .unwrap();
    state
        .watch_screen_share(uid2, sid2, uid, ch.channel_id)
        .await
        .unwrap();
    let cleanup = state
        .cleanup_screen_shares_for_user(uid, sid, ch.channel_id)
        .await;
    assert_eq!(cleanup.stopped_sharer_user_id, Some(uid));
    assert!(cleanup.viewers_to_notify_stopped.contains(&sid2));
}

/// Whose media queues `sharer`'s fan holds, of `people`; `None` without a fan. Each
/// queue is in it once, and nothing else is.
fn fanned(
    state: &ServerState,
    sharer: UserId,
    people: &[(UserId, mpsc::Sender<Bytes>)],
) -> Option<Vec<UserId>> {
    let fan = state.share_fans.get(&sharer)?;
    let mut who: Vec<UserId> = people
        .iter()
        .filter(|(uid, tx)| {
            fan.local
                .iter()
                .any(|(viewer, t)| t.same_channel(tx) && viewer == uid)
        })
        .map(|&(uid, _)| uid)
        .collect();
    who.sort();
    assert_eq!(fan.local.len(), who.len(), "a queue twice, or a stranger's");
    assert!(fan.feeds.is_empty());
    Some(who)
}

#[tokio::test]
async fn the_fan_follows_who_watches() {
    let state = make_state();
    let names = ["alice", "bob", "carol", "dan", "erin"];
    let people: Vec<(UserId, SessionId)> = names.iter().map(|n| add_user(&state, n)).collect();
    let queues: Vec<(UserId, mpsc::Sender<Bytes>)> = people
        .iter()
        .map(|&(uid, sid)| (uid, state.sessions.get(&sid).unwrap().media_tx.clone()))
        .collect();
    let [alice, bob, carol, dan, erin] = [0, 1, 2, 3, 4].map(|i| people[i].0);
    let ch = state
        .create_channel("Room".into(), None, ProximityMode::Off, false, false, alice)
        .await
        .unwrap()
        .channel_id;
    for &(uid, sid) in &people {
        state.join_channel(uid, sid, ch, None).await.unwrap();
    }
    let fan = |sharer| fanned(&state, sharer, &queues);

    // Start
    assert_eq!(fan(alice), None);
    state
        .start_screen_share(alice, alice, ch, VideoCodec::H264, 1080)
        .await
        .unwrap();
    assert_eq!(fan(alice), Some(vec![]));
    assert_eq!(state.share_fans.get(&alice).unwrap().channel_id, ch);

    // Watch, and the same watch again
    state.watch_screen_share(bob, bob, alice, ch).await.unwrap();
    assert_eq!(fan(alice), Some(vec![bob]));
    state.watch_screen_share(bob, bob, alice, ch).await.unwrap();
    assert_eq!(fan(alice), Some(vec![bob]));

    // A watch of another share takes Bob out of Alice's
    state
        .start_screen_share(carol, carol, ch, VideoCodec::H264, 1080)
        .await
        .unwrap();
    state.watch_screen_share(bob, bob, carol, ch).await.unwrap();
    assert_eq!(fan(alice), Some(vec![]));
    assert_eq!(fan(carol), Some(vec![bob]));

    // Stop watching
    state.watch_screen_share(dan, dan, carol, ch).await.unwrap();
    assert_eq!(fan(carol), Some(vec![bob, dan]));
    state
        .stop_watching_screen_share(bob, bob, ch)
        .await
        .unwrap();
    assert_eq!(fan(carol), Some(vec![dan]));

    // The cleanup of a viewer leaving
    state.watch_screen_share(bob, bob, alice, ch).await.unwrap();
    assert_eq!(fan(alice), Some(vec![bob]));
    state.cleanup_screen_shares_for_user(bob, bob, ch).await;
    assert_eq!(fan(alice), Some(vec![]));

    // A viewer's session gone, though nothing took it out of `viewers`
    state.remove_session(dan).await.unwrap();
    assert_eq!(fan(carol), Some(vec![]));

    // The sharer stops, and the cleanup of a sharer leaving
    state
        .watch_screen_share(erin, erin, carol, ch)
        .await
        .unwrap();
    assert_eq!(fan(carol), Some(vec![erin]));
    state.stop_screen_share(carol, carol, ch).await.unwrap();
    assert_eq!(fan(carol), None);
    state.cleanup_screen_shares_for_user(alice, alice, ch).await;
    assert_eq!(fan(alice), None);

    // A sharer's session gone
    state
        .start_screen_share(erin, erin, ch, VideoCodec::H264, 1080)
        .await
        .unwrap();
    assert_eq!(fan(erin), Some(vec![]));
    state.remove_session(erin).await.unwrap();
    assert_eq!(fan(erin), None);
}

/// A share left behind in a channel its sharer moved out of takes nothing from the share
/// they started since: not when somebody watches it, nor when it is ended.
#[tokio::test]
async fn a_share_left_behind_does_not_touch_the_fan_in_force() {
    let state = make_state();
    let (alice, _) = add_user(&state, "alice");
    let (bob, _) = add_user(&state, "bob");
    let (carol, _) = add_user(&state, "carol");
    let queues: Vec<_> = [bob, carol]
        .map(|uid| (uid, state.sessions.get(&uid).unwrap().media_tx.clone()))
        .into();
    let mut rooms = Vec::new();
    for name in ["One", "Two"] {
        rooms.push(
            state
                .create_channel(name.into(), None, ProximityMode::Off, false, false, alice)
                .await
                .unwrap()
                .channel_id,
        );
    }
    let [one, two] = [rooms[0], rooms[1]];
    state.join_channel(alice, alice, one, None).await.unwrap();
    state.join_channel(carol, carol, one, None).await.unwrap();
    state
        .start_screen_share(alice, alice, one, VideoCodec::H264, 1080)
        .await
        .unwrap();
    // Moved without the share in `one` ended. No second share starts then
    // (`a_sharer_with_a_share_left_behind_starts_no_second_one`); should one, as here
    // with the flag put down by hand, the fan of the share in force is its own
    state.join_channel(alice, alice, two, None).await.unwrap();
    state.sessions.get_mut(&alice).unwrap().is_screen_sharing = false;
    state.join_channel(bob, bob, two, None).await.unwrap();
    state
        .start_screen_share(alice, alice, two, VideoCodec::H264, 1080)
        .await
        .unwrap();
    state
        .watch_screen_share(bob, bob, alice, two)
        .await
        .unwrap();

    state
        .watch_screen_share(carol, carol, alice, one)
        .await
        .unwrap();
    assert_eq!(fanned(&state, alice, &queues), Some(vec![bob]));
    state.stop_screen_share(alice, alice, one).await.unwrap();
    assert_eq!(fanned(&state, alice, &queues), Some(vec![bob]));
    assert_eq!(state.share_fans.get(&alice).unwrap().channel_id, two);
}

/// A share left in a room its sharer was moved out of, until that move's cleanup ends it:
/// a stop asked of the new room does not end it, and no second share of the same sharer
/// starts beside it. Past `channels` a share is known by its sharer alone, so two would
/// feed each other's edges and end each other there.
#[tokio::test]
async fn a_sharer_with_a_share_left_behind_starts_no_second_one() {
    let state = make_state();
    let (alice, _) = add_user(&state, "alice");
    let mut rooms = Vec::new();
    for name in ["One", "Two"] {
        rooms.push(
            state
                .create_channel(name.into(), None, ProximityMode::Off, false, false, alice)
                .await
                .unwrap()
                .channel_id,
        );
    }
    let [one, two] = [rooms[0], rooms[1]];
    state.join_channel(alice, alice, one, None).await.unwrap();
    state
        .start_screen_share(alice, alice, one, VideoCodec::H264, 1080)
        .await
        .unwrap();
    state.join_channel(alice, alice, two, None).await.unwrap();
    assert!(state.stop_screen_share(alice, alice, two).await.is_err());
    assert!(state.sessions.get(&alice).unwrap().is_screen_sharing);
    assert!(state
        .start_screen_share(alice, alice, two, VideoCodec::H264, 1080)
        .await
        .is_err());
    // A cleanup of another room it is in leaves it up too
    state
        .cleanup_screen_shares_for_user(alice, alice, two)
        .await;
    assert!(state.sessions.get(&alice).unwrap().is_screen_sharing);
    // The cleanup of the room it was left in ends it: then a share may start
    state
        .cleanup_screen_shares_for_user(alice, alice, one)
        .await;
    assert!(!state.sessions.get(&alice).unwrap().is_screen_sharing);
    state
        .start_screen_share(alice, alice, two, VideoCodec::H264, 1080)
        .await
        .unwrap();
    // And a stop asked of a room with none, with none left anywhere, puts it down
    state
        .channels
        .write()
        .await
        .get_mut(&two)
        .unwrap()
        .screen_shares
        .clear();
    assert!(state.stop_screen_share(alice, alice, two).await.is_err());
    assert!(!state.sessions.get(&alice).unwrap().is_screen_sharing);
}

/// What a sharer heard, in a form tests compare.
#[derive(Debug, PartialEq)]
enum Heard {
    Count(u32),
    Summary {
        reporters: u32,
        viewers: u32,
    },
    Links {
        viewers: u32,
        dropped: u32,
        behind: u32,
    },
}

/// What a control queue holds, waiting for no more.
async fn heard(rx: &mut voipc_relay_control::ControlRx) -> Vec<Heard> {
    let mut out = Vec::new();
    while let Ok(Some(frame)) =
        tokio::time::timeout(std::time::Duration::from_millis(20), rx.recv()).await
    {
        let mut buf = bytes::BytesMut::from(&frame[..]);
        let payload = voipc_protocol::codec::try_decode_frame(&mut buf)
            .unwrap()
            .unwrap();
        out.push(
            match voipc_protocol::codec::decode_server_msg(&payload).unwrap() {
                ServerMessage::ViewerCountChanged { viewer_count } => Heard::Count(viewer_count),
                ServerMessage::VideoLossSummary { reporters, viewers } => {
                    Heard::Summary { reporters, viewers }
                }
                ServerMessage::ShareLinkSummary {
                    viewers,
                    dropped,
                    behind,
                } => Heard::Links {
                    viewers,
                    dropped,
                    behind,
                },
                other => panic!("not news of the viewers: {other:?}"),
            },
        );
    }
    out
}

fn summary(reporters: u32, viewers: u32) -> Heard {
    Heard::Summary { reporters, viewers }
}

/// A report counts for 2 s, as in the apps' own tally; a summary goes only after a new
/// report, and a report of no loss is none.
#[tokio::test]
async fn a_loss_report_counts_in_the_summary_for_2_s() {
    let (tx, mut rx) = voipc_relay_control::control_queue(Arc::default());
    let mut news = ShareNews::new(tx);
    news.viewers_now(9);
    assert_eq!(heard(&mut rx).await, [Heard::Count(9)]);

    news.loss(11, 3, 50, 0);
    assert_eq!(heard(&mut rx).await, [], "kept for the tick");
    news.tick(500, LinkCounts::default());
    assert_eq!(heard(&mut rx).await, [summary(1, 9)]);
    news.loss(12, 1, 50, 1_500);
    news.tick(1_600, LinkCounts::default());
    assert_eq!(heard(&mut rx).await, [summary(2, 9)], "11 still counts");
    news.tick(2_600, LinkCounts::default());
    assert_eq!(heard(&mut rx).await, [], "nothing new");
    news.loss(13, 2, 50, 3_000);
    news.loss(14, 0, 60, 3_000);
    news.tick(3_100, LinkCounts::default());
    assert_eq!(
        heard(&mut rx).await,
        [summary(2, 9)],
        "11 is past its 2 s, and 14 lost nothing"
    );
}

/// 4.6: the link counts go once a second while there is something to say, once more when it
/// is over, and never past how many watch.
#[tokio::test]
async fn link_counts_go_while_there_is_something_to_say_and_once_when_it_is_over() {
    let (tx, mut rx) = voipc_relay_control::control_queue(Arc::default());
    let mut news = ShareNews::new(tx);
    news.viewers_now(2);
    assert_eq!(heard(&mut rx).await, [Heard::Count(2)]);
    let links = |dropped, behind| LinkCounts { dropped, behind };
    news.tick(0, links(0, 0));
    assert_eq!(heard(&mut rx).await, [], "nothing to say");
    news.tick(1_000, links(1, 0));
    news.tick(2_000, links(1, 1));
    // A viewer that left within the second still counted: never past how many watch
    news.viewers_now(1);
    news.tick(3_000, links(2, 2));
    news.tick(4_000, links(0, 0));
    news.tick(5_000, links(0, 0));
    let said = |viewers, dropped, behind| Heard::Links {
        viewers,
        dropped,
        behind,
    };
    assert_eq!(
        heard(&mut rx).await,
        [
            said(2, 1, 0),
            said(2, 1, 1),
            Heard::Count(1),
            said(1, 1, 1),
            said(1, 0, 0),
        ]
    );
}

/// A count that moves and comes back within the second is no news for the sharer.
#[tokio::test]
async fn a_count_back_where_it_was_by_the_tick_is_not_sent() {
    let (tx, mut rx) = voipc_relay_control::control_queue(Arc::default());
    let mut news = ShareNews::new(tx);
    news.viewers_now(1);
    news.viewers_now(2);
    news.tick(0, LinkCounts::default());
    assert_eq!(heard(&mut rx).await, [Heard::Count(1), Heard::Count(2)]);
    news.viewers_now(3);
    news.viewers_now(2);
    news.tick(1_000, LinkCounts::default());
    assert_eq!(heard(&mut rx).await, []);
}

/// One sender's talk cannot take what the others behind its address may send the same person,
/// and no talk takes the keys' part. A "key" too large to be one counts as talk.
#[test]
fn an_addresss_budget_leaves_room_for_keys_and_for_a_second_sender() {
    let state = make_state();
    let (_, target) = add_user(&state, "target");
    let ip: IpAddr = "10.9.0.1".parse().unwrap();
    let mut target = state.sessions.get_mut(&target).unwrap();
    let big = 60 * 1024;
    let mut spend = |sender: SessionId, key: bool, bytes: usize| {
        (0..100_000)
            .take_while(|_| target.takes_from(ip, sender, key, bytes))
            .count()
    };
    let first = spend(71, false, big);
    assert_eq!(first, 25, "three quarters of 2 MiB");
    assert_eq!(spend(71, true, big), 0, "no key is that large");
    assert_eq!(spend(72, false, big), 9, "the rest is its neighbours'");
    assert_eq!(spend(73, false, big), 0);
    assert!(spend(71, true, 2_500) > 500, "keys have their own");
    assert_eq!(spend(72, true, 2_500), 0, "one for the address");
}
