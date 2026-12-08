use super::*;
use voipc_protocol::types::GroupStyle;

fn styled(badge: &str, color: Option<u32>) -> GroupStyle {
    GroupStyle {
        badge: badge.into(),
        color,
        section: true,
    }
}

async fn answer(c: &mut Client, op: AdminOp) -> AccountReply {
    c.send(&admin_op(op, None)).await;
    let ServerMessage::Account(r) = c.expect("the answer", admin_answer).await else {
        unreachable!()
    };
    r
}

async fn styles(c: &mut Client) -> Vec<GroupStyle> {
    let ServerMessage::GroupStyles { groups } = c
        .expect("the styles", |m| {
            matches!(m, ServerMessage::GroupStyles { .. })
        })
        .await
    else {
        unreachable!()
    };
    groups
}

/// An account holding `roles:admin` and nothing more, with codes on.
async fn group_keeper(state: &Arc<ServerState>, name: &str) -> (Client, AccountInfo) {
    group(state, "keepers", None, &["roles:admin"]).await;
    let (mut c, info) = register(state, name).await;
    totp_on(&mut c).await;
    give(state, info.id, "keepers", true).await;
    (c, info)
}

#[tokio::test]
async fn colour_and_order_reach_everybody_and_outlast_a_connection() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", Some("Crew"), &[]).await;
    group(&state, "lead", Some("Lead"), &[]).await;
    group(&state, "quiet", None, &[]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut guest = connect(&state, "guest#1234", lo).await;
    assert_eq!(
        styles(&mut guest).await,
        [
            styled("mod", None),
            styled("Crew", None),
            styled("Lead", None)
        ],
        "those with privileges first, then by name, and a group with no badge is not told"
    );

    answer(
        &mut ann,
        AdminOp::GroupStyle {
            name: "lead".into(),
            color: Some(0xff8800),
            section: true,
        },
    )
    .await;
    assert_eq!(
        styles(&mut guest).await,
        [
            styled("mod", None),
            styled("Crew", None),
            styled("Lead", Some(0xff8800))
        ]
    );

    let names = ["lead", "admin", "crew", "moderator", "quiet", "user"]
        .map(String::from)
        .to_vec();
    let reply = answer(
        &mut ann,
        AdminOp::GroupOrder {
            names: names.clone(),
        },
    )
    .await;
    let AccountReply::Admin(AdminReply::Groups { groups }) = reply else {
        panic!("{reply:?}");
    };
    assert_eq!(
        groups.iter().map(|g| g.name.clone()).collect::<Vec<_>>(),
        names,
        "the panel lists them as the server shows them"
    );
    assert_eq!(
        styles(&mut guest).await,
        [
            styled("Lead", Some(0xff8800)),
            styled("Crew", None),
            styled("mod", None)
        ]
    );

    // A colour later keeps the place, and a place the colour
    answer(
        &mut ann,
        AdminOp::GroupStyle {
            name: "crew".into(),
            color: Some(1),
            section: true,
        },
    )
    .await;
    assert_eq!(
        styles(&mut guest).await,
        [
            styled("Lead", Some(0xff8800)),
            styled("Crew", Some(1)),
            styled("mod", None)
        ]
    );

    let mut late = connect(&state, "late#1234", lo).await;
    assert_eq!(
        styles(&mut late).await,
        [
            styled("Lead", Some(0xff8800)),
            styled("Crew", Some(1)),
            styled("mod", None)
        ],
        "told at connect"
    );
}

#[tokio::test]
async fn the_top_badges_are_the_ones_a_row_keeps() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    for (name, badge) in [("a1", "A"), ("b2", "B"), ("c3", "C"), ("d4", "D")] {
        group(&state, name, Some(badge), &[]).await;
    }
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (_bob, bi) = register(&state, "bob").await;
    for g in ["a1", "b2", "c3", "d4"] {
        give(&state, bi.id, g, true).await;
    }
    let relay = state.accounts.clone().unwrap();
    let bob = relay
        .store()
        .user_by_id(AccountId(bi.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        relay.standing(&bob, &[]).await.unwrap().badges,
        ["A", "B", "C"]
    );

    let names = ["d4", "c3", "admin", "b2", "a1", "moderator", "user"]
        .map(String::from)
        .to_vec();
    answer(&mut ann, AdminOp::GroupOrder { names }).await;
    let standing = relay.standing(&bob, &[]).await.unwrap();
    assert_eq!(standing.badges, ["D", "C", "B"]);
    assert_eq!(
        standing.groups.len(),
        5,
        "the order cuts badges, never groups"
    );
}

#[tokio::test]
async fn nobody_styles_or_climbs_over_a_group_they_could_not_make() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", Some("Crew"), &[]).await;
    group(&state, "mods", Some("Mod"), &["voipc:kick"]).await;
    group(&state, "team", Some("Team"), &[]).await;
    let (mut kim, _) = group_keeper(&state, "kim").await;
    let (mut bob, _) = register(&state, "bob").await;

    // Holding nothing: not even a colour
    let r = answer(
        &mut bob,
        AdminOp::GroupStyle {
            name: "crew".into(),
            color: Some(1),
            section: true,
        },
    )
    .await;
    assert!(matches!(r, AccountReply::Error { .. }), "{r:?}");
    let r = answer(&mut bob, AdminOp::GroupOrder { names: vec![] }).await;
    assert!(matches!(r, AccountReply::Error { .. }), "{r:?}");

    // Holding `roles:admin`: not a group with more in it than they hold
    let r = answer(
        &mut kim,
        AdminOp::GroupStyle {
            name: "mods".into(),
            color: Some(1),
            section: true,
        },
    )
    .await;
    assert!(matches!(r, AccountReply::Error { .. }), "{r:?}");
    let r = answer(
        &mut kim,
        AdminOp::GroupStyle {
            name: "crew".into(),
            color: Some(0x100_0000),
            section: true,
        },
    )
    .await;
    assert!(
        matches!(r, AccountReply::Error { .. }),
        "not a colour: {r:?}"
    );
    let r = answer(
        &mut kim,
        AdminOp::GroupStyle {
            name: "crew".into(),
            color: Some(1),
            section: true,
        },
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
        "{r:?}"
    );

    // `admin`, `moderator` and `mods` are out of kim's reach: each stays where it
    // is, and nothing crosses one. Between them she moves what she likes.
    let relay = state.accounts.clone().unwrap();
    let now: Vec<String> = relay
        .groups_in_order()
        .await
        .unwrap()
        .into_iter()
        .map(|(r, _)| r.name)
        .collect();
    let at = |name: &str| now.iter().position(|n| n == name).unwrap();
    assert!(
        at("mods") < at("crew") && at("mods") < at("team"),
        "{now:?}"
    );
    assert!(at("keepers") < at("moderator"), "{now:?}");
    let swapped = |a: &str, b: &str| {
        let mut names = now.clone();
        names.swap(at(a), at(b));
        names
    };
    let order = |names: Vec<String>| AdminOp::GroupOrder { names };

    let r = answer(&mut kim, order(swapped("admin", "keepers"))).await;
    assert!(
        matches!(r, AccountReply::Error { .. }),
        "moves the admins: {r:?}"
    );
    let r = answer(&mut kim, order(swapped("team", "keepers"))).await;
    assert!(
        matches!(r, AccountReply::Error { .. }),
        "team past mods: {r:?}"
    );
    let mut short = now.clone();
    short.pop();
    let r = answer(&mut kim, order(short.clone())).await;
    assert!(matches!(r, AccountReply::Error { .. }), "one short: {r:?}");
    short.push(short[0].clone());
    let r = answer(&mut kim, order(short)).await;
    assert!(matches!(r, AccountReply::Error { .. }), "one twice: {r:?}");

    let wanted = swapped("crew", "team");
    let r = answer(&mut kim, order(wanted.clone())).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
        "{r:?}"
    );
    let shown: Vec<String> = relay
        .groups_in_order()
        .await
        .unwrap()
        .into_iter()
        .map(|(r, _)| r.name)
        .collect();
    assert_eq!(shown, wanted);
}

#[tokio::test]
async fn a_name_is_no_way_to_climb_and_one_badge_on_two_groups_is_one_badge() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "00-mine", Some("Mine"), &[]).await;
    group(&state, "staff-a", Some("Staff"), &[]).await;
    group(&state, "staff-b", Some("Staff"), &[]).await;
    let relay = state.accounts.clone().unwrap();
    let names: Vec<String> = relay
        .groups_in_order()
        .await
        .unwrap()
        .into_iter()
        .map(|(r, _)| r.name)
        .collect();
    let at = |name: &str| names.iter().position(|n| n == name).unwrap();
    assert!(
        at("admin") < at("00-mine") && at("moderator") < at("00-mine"),
        "{names:?}"
    );

    // A row draws its badges keyed by their text, so a repeat would stop every
    // client showing this member
    let (_bob, bi) = register(&state, "bob").await;
    give(&state, bi.id, "staff-a", true).await;
    give(&state, bi.id, "staff-b", true).await;
    let bob = relay
        .store()
        .user_by_id(AccountId(bi.id))
        .await
        .unwrap()
        .unwrap();
    let standing = relay.standing(&bob, &[]).await.unwrap();
    assert_eq!(standing.badges, ["Staff"]);
    assert_eq!(standing.my_badges, ["Staff"]);
    let styles = relay.group_styles().await.unwrap();
    assert_eq!(styles.iter().filter(|s| s.badge == "Staff").count(), 1);
}

#[tokio::test]
async fn a_groups_section_can_be_turned_off_and_keeps_its_colour_and_place() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", Some("Crew"), &[]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut guest = connect(&state, "guest#1234", lo).await;
    let crew_of = |list: Vec<GroupStyle>| list.into_iter().find(|s| s.badge == "Crew").unwrap();
    assert!(
        crew_of(styles(&mut guest).await).section,
        "on until someone turns it off"
    );

    let r = answer(
        &mut ann,
        AdminOp::GroupStyle {
            name: "crew".into(),
            color: Some(7),
            section: false,
        },
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
        "{r:?}"
    );
    let crew = crew_of(styles(&mut guest).await);
    assert_eq!((crew.color, crew.section), (Some(7), false));

    // Moving it changes neither, and someone arriving later hears the same
    let relay = state.accounts.clone().unwrap();
    let mut names: Vec<String> = relay
        .groups_in_order()
        .await
        .unwrap()
        .into_iter()
        .map(|(r, _)| r.name)
        .collect();
    names.reverse();
    answer(&mut ann, AdminOp::GroupOrder { names }).await;
    let mut late = connect(&state, "late#1234", lo).await;
    let crew = crew_of(styles(&mut late).await);
    assert_eq!((crew.color, crew.section), (Some(7), false));
}

#[tokio::test]
async fn a_deleted_group_takes_its_style_along() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", Some("Crew"), &[]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let relay = state.accounts.clone().unwrap();
    answer(
        &mut ann,
        AdminOp::GroupStyle {
            name: "crew".into(),
            color: Some(7),
            section: true,
        },
    )
    .await;
    let crew = relay.store().role_by_name("crew").await.unwrap().unwrap();
    relay.store().delete_role(crew.id).await.unwrap();
    group(&state, "crew", Some("Crew"), &[]).await;
    assert_eq!(
        relay.group_styles().await.unwrap(),
        [styled("mod", None), styled("Crew", None)]
    );
}
