use super::*;
use crate::api::RateGate;
use crate::fixture;
use crate::mock::{Mock, BIG_GUILD};
use serde_json::Value;
use std::sync::Arc;

const G: u64 = fixture::GUILD;

async fn read_fixture() -> Read {
    let api = Api::with_gate(Arc::new(fixture::mock()), RateGate::new(7));
    read(&api, G).await.unwrap()
}

async fn read_v2() -> Read {
    let mock = Arc::new(fixture::mock());
    mock.use_v2();
    let api = Api::with_gate(mock, RateGate::new(7));
    read(&api, G).await.unwrap()
}

fn by_name<'a>(plan: &'a Plan, name: &str) -> &'a PlanChannel {
    plan.channels
        .iter()
        .find(|c| c.final_name == name)
        .unwrap_or_else(|| panic!("no channel called {name}"))
}

fn planned(layout: &Layout, id: u64) -> &Planned {
    layout
        .channels
        .iter()
        .find(|c| c.row.dc_id == id)
        .unwrap_or_else(|| panic!("no channel {id}"))
}

#[tokio::test(start_paused = true)]
async fn a_name_from_discord_cannot_turn_the_wizards_words_around() {
    // W1-38: an override in a name would turn the words after it around, the
    // privileges waiting for an OK among them
    let mut read = read_fixture().await;
    let flip = "\u{202E}nimda";
    read.guild.name = format!("Guild{flip}");
    for r in read.roles.iter_mut() {
        r.name = format!("{}{flip}", r.name);
    }
    for c in read.channels.iter_mut() {
        c.name = format!("{}{flip}", c.name);
    }
    let plan = build(&read, &fixture::here());
    let drawn: Vec<&str> = std::iter::once(plan.guild.name.as_str())
        .chain(plan.roles.iter().map(|r| r.name.as_str()))
        .chain(plan.channels.iter().map(|c| c.name.as_str()))
        .chain(plan.categories.iter().map(|c| c.name.as_str()))
        .chain(plan.warnings.iter().map(|w| w.text.as_str()))
        .chain(plan.report_preview.iter().map(String::as_str))
        .collect();
    assert!(drawn.iter().all(|s| !s.contains('\u{202E}')), "{drawn:?}");
    assert!(plan.roles.iter().any(|r| r.name == "Adminnimda"));
    assert_eq!(drawn_name("\u{2800}"), "(no name)");
}

#[tokio::test(start_paused = true)]
async fn the_fixture_shows_each_of_its_traps() {
    let read = read_fixture().await;
    let here = fixture::here();
    let plan = build(&read, &here);
    assert_eq!(plan.guild.id, G.to_string());
    assert!(plan.bot.admin && plan.bot.member_intent && plan.bot.content_intent);
    assert!(plan.blocks.is_empty(), "{:?}", plan.blocks);
    assert!(!plan.delta);

    // Text `general` keeps its name; voice `General` cannot have it. A clash is numbered
    assert_eq!(by_name(&plan, "general").id, fixture::GENERAL.to_string());
    assert_eq!(by_name(&plan, "General voice").name, "General");
    assert_eq!(by_name(&plan, "lounge-2").name, "lounge");
    // Text in a category before its voice, categories in Discord's order
    let order: Vec<&str> = plan
        .channels
        .iter()
        .map(|c| c.final_name.as_str())
        .collect();
    let at = |name: &str| order.iter().position(|n| *n == name).unwrap();
    assert!(at("general") < at("lounge"));
    assert!(at("lounge") < at("General voice"));
    assert!(at("General voice") < at("help"));

    // A private channel nobody passes: closed, never open, and needing the tick
    let vault = by_name(&plan, "vault");
    assert!(vault.private);
    assert!(!vault.see.open && vault.see.roles.is_empty());
    assert!(!vault.messages_on);
    assert!(!vault.left_out);
    // A gated one lists who passes, and neither the bot's role nor the memberless one
    let staff = by_name(&plan, "staff");
    assert!(staff.private && !staff.messages_on);
    assert!(!staff.see.open);
    assert_eq!(staff.see.roles.len(), 3, "{:?}", staff.see.roles);
    assert!(staff
        .lossy
        .iter()
        .any(|l| l.contains(&fixture::EVA.to_string())));
    // 20 allowed roles: the 16 largest
    let teams = by_name(&plan, "teams");
    assert_eq!(teams.see.roles.len(), 16);
    // A role with a VIEW deny turns a public channel private, and it starts off
    let dark = by_name(&plan, "after-dark");
    assert!(dark.private && !dark.messages_on);
    assert!(dark.private_why.contains("@Muted"));
    // A SEND deny does not
    let general = by_name(&plan, "general");
    assert!(general.see.open && general.speak.open);
    assert!(general.messages_on && !general.private);
    assert!(general.lossy.iter().any(|l| l.contains("@Muted")));
    // Read-only: only who could write
    let news = by_name(&plan, "news");
    assert!(news.see.open);
    assert_eq!(news.speak.roles, [fixture::MODERATORS.to_string()]);
    // View without history
    let logs = by_name(&plan, "old-logs");
    assert!(!logs.messages_on);
    // Forums, media and stages
    assert_eq!(by_name(&plan, "help").kind, model::FORUM);
    assert!(by_name(&plan, "help").messages.unwrap() > 0);
    assert!(by_name(&plan, "help").messages_on);
    // A directory is noted and not listed
    assert!(!order.contains(&"directory"));
    assert!(plan.report_preview.iter().any(|n| n.contains("directory")));
    // The role named Admin is a role like any other, its power spelled out
    let admin = plan.roles.iter().find(|r| r.name == "Admin").unwrap();
    assert!(admin.power.contains(&"voipc:kick".to_string()));
    assert!(!admin.power.iter().any(|p| p.contains('*')));
    let managed = plan.roles.iter().find(|r| r.managed).unwrap();
    assert_eq!(managed.members, Some(1));
    // Counts
    assert_eq!(plan.bans, 3);
    assert_eq!(plan.threads.private_skipped, 1);
    assert!(
        plan.threads.active >= 2 && plan.threads.archived >= 2,
        "{:?}",
        plan.threads
    );
    assert!(plan.estimate.messages > 0);
    assert!(plan.estimate.bytes > 0 && plan.estimate.secs_low > 0);
    assert!(plan.estimate.secs_high >= plan.estimate.secs_low);
}

/// Server Booster, and a streaming service's subscribers: Discord manages those roles as it
/// does a bot's, and people hold them.
#[tokio::test(start_paused = true)]
async fn a_role_discord_hands_out_to_people_comes_and_opens_its_channel() {
    const BOOSTER: u64 = 1_190_000_000_000_000_999;
    let mut read = read_fixture().await;
    let here = fixture::here();
    read.roles.push(Role {
        id: BOOSTER,
        name: "Server Booster".into(),
        managed: true,
        ..Role::default()
    });
    read.role_counts.as_mut().unwrap().insert(BOOSTER, 3);
    let vault = read.channels.iter_mut().find(|c| c.id == fixture::VAULT);
    vault.unwrap().permission_overwrites.push(model::Overwrite {
        id: BOOSTER,
        allow: discord::VIEW_CHANNEL,
        ..model::Overwrite::default()
    });
    let vault_for = |read: &Read| by_name(&build(read, &here), "vault").see.roles.clone();
    let says_bots = |read: &Read| {
        let says = "@Server Booster: a bot's own role";
        let plan = build(read, &here);
        plan.report_preview.iter().any(|n| n.contains(says))
    };
    let named = |read: &Read| {
        let made = layout(read, &here, &default_choices(read, &here));
        made.names(read, &here).roles.contains_key(&BOOSTER)
    };
    assert_eq!(vault_for(&read), [BOOSTER.to_string()]);
    assert!(!says_bots(&read) && named(&read));
    // The control: the same role a bot's
    read.roles.last_mut().unwrap().tags.bot_id = Some(7);
    assert!(vault_for(&read).is_empty());
    assert!(says_bots(&read) && !named(&read));
}

#[tokio::test(start_paused = true)]
async fn a_channel_row_says_what_the_docs_say_it_should() {
    let read = read_fixture().await;
    let here = fixture::here();
    let made = layout(&read, &here, &default_choices(&read, &here));
    let news = planned(&made, fixture::NEWS);
    assert!(news.row.announce && news.row.text);
    let dark = planned(&made, fixture::AFTER_DARK);
    assert!(dark.row.nsfw);
    let lounge = planned(&made, fixture::LOUNGE);
    assert_eq!(lounge.row.slow_mode_secs, 5);
    assert_eq!(lounge.row.category, Some(fixture::TALK));
    let voice = made
        .channels
        .iter()
        .find(|c| c.row.name == "General voice")
        .unwrap();
    assert!(!voice.row.text);
    assert_eq!(voice.row.max_users, 10);
    assert_eq!(made.categories.len(), 3);
    // Discord's own maximum is ours too, and past it is clipped rather than refused
    let mut fast = read.channels[0].clone();
    fast.rate_limit_per_user = 100_000;
    assert_eq!(fast.rate_limit_per_user.min(voipc_max_slow()), 21_600);
}

#[tokio::test(start_paused = true)]
async fn the_open_names_are_what_may_be_spoken_of() {
    let read = read_fixture().await;
    let here = fixture::here();
    let choices = Choices {
        left_out: HashSet::from([fixture::LOUNGE]),
        ..default_choices(&read, &here)
    };
    let made = layout(&read, &here, &choices);
    let open = made.open_names();
    assert_eq!(open[&fixture::GENERAL], "general");
    // Left out, and private: no `<#id>` of either says what it is called
    assert!(!open.contains_key(&fixture::LOUNGE));
    assert!(!open.contains_key(&fixture::STAFF));
    assert!(!open.contains_key(&fixture::VAULT));
}

#[tokio::test(start_paused = true)]
async fn the_names_of_a_run_hold_only_what_comes() {
    let read = read_fixture().await;
    let here = fixture::here();
    let choices = default_choices(&read, &here);
    let names = layout(&read, &here, &choices).names(&read, &here);
    assert!(names.anonymise);
    assert_eq!(names.channels[&fixture::GENERAL], "general");
    assert!(!names.channels.contains_key(&fixture::STAFF));
    assert_eq!(names.roles[&fixture::MODERATORS], "Moderators");
    // A bot's own role does not come, nor @everyone
    assert!(read
        .roles
        .iter()
        .filter(|r| r.is_bots())
        .all(|r| !names.roles.contains_key(&r.id)));
    assert!(!names.roles.contains_key(&G));
    assert_eq!(names.emotes.len(), 6);
    // With their toggles off, none of them is spoken of
    let mut off = choices.clone();
    off.options.roles = false;
    off.options.emotes = false;
    off.options.anonymise = false;
    let names = layout(&read, &here, &off).names(&read, &here);
    assert!(names.roles.is_empty() && names.emotes.is_empty());
    assert!(!names.anonymise);
    // An emote from an earlier run still reads as itself
    let pog = read.emojis.iter().find(|e| e.name == "pog").unwrap().id;
    let mut here = fixture::here();
    here.cursors.insert(pog, 1);
    let made = layout(&read, &here, &default_choices(&read, &here));
    assert!(made.emotes.iter().all(|e| e.id != pog));
    assert_eq!(made.names(&read, &here).emotes[&pog], "pog");
}

#[tokio::test(start_paused = true)]
async fn with_roles_off_the_kept_report_names_no_role() {
    let read = read_fixture().await;
    let here = fixture::here();
    let mut choices = default_choices(&read, &here);
    let on = layout(&read, &here, &choices).report().kept();
    assert!(on.contains("@Muted") && on.contains("@Moderators"), "{on}");
    choices.options.roles = false;
    let made = layout(&read, &here, &choices);
    let off = made.report().kept();
    assert!(
        !off.contains("@Muted") && !off.contains("@Moderators"),
        "{off}"
    );
    // They are still on the screen
    let screen = made.report().end_screen().join("\n");
    assert!(screen.contains("@Muted") && screen.contains("@Moderators"));
}

#[tokio::test(start_paused = true)]
async fn a_left_out_channel_stays_out_on_a_delta() {
    let read = read_fixture().await;
    let mut here = fixture::here();
    // Everything was imported but `lounge`, left out, whose rows the relay never heard of
    for ch in read.channels.iter().filter(|c| c.comes_over()) {
        if ch.id != fixture::LOUNGE {
            here.cursors.insert(ch.id, 5);
        }
    }
    here.last_started_ms = Some(fixture::NOW_MS);
    here.facts.last_options = Some(default_options(&here));
    let choices = default_choices(&read, &here);
    assert!(choices.left_out.contains(&fixture::LOUNGE));
    let made = layout(&read, &here, &choices);
    assert!(made.channels.iter().all(|c| c.row.dc_id != fixture::LOUNGE));
    let plan = build(&read, &here);
    assert!(plan.delta);
    let row = plan
        .channels
        .iter()
        .find(|c| c.id == fixture::LOUNGE.to_string())
        .unwrap();
    assert!(row.left_out);
    assert!(row.left_out_why.contains("Left out last time"));
    // It shows, so it can be put back; and only `lounge` went that way
    assert!(plan.channels.iter().filter(|c| c.left_out).count() == 1);
    // The control: on a first run there is no such memory
    let first = fixture::here();
    assert!(!default_choices(&read, &first)
        .left_out
        .contains(&fixture::LOUNGE));
}

/// "What does not come" speaks of what a run makes. The relay leaves a row of its own as it
/// stands, whatever the gate it is sent, so nothing lost from that gate is lost.
#[tokio::test(start_paused = true)]
async fn a_gate_the_relay_would_not_take_is_not_said_to_lose_anything() {
    let read = read_fixture().await;
    let says = |plan: &Plan, channel: &str| {
        let about = format!("#{channel}: ");
        plan.report_preview.iter().any(|n| n.starts_with(&about))
    };
    let first = build(&read, &fixture::here());
    assert!(says(&first, "general"), "{:?}", first.report_preview);
    let mut here = fixture::here();
    here.cursors.insert(fixture::GENERAL, 5);
    let delta = build(&read, &here);
    assert!(!says(&delta, "general"), "{:?}", delta.report_preview);
    // The control: one that is still to be made, by this same dry-run
    assert!(says(&delta, "old-logs"), "{:?}", delta.report_preview);
}

/// A run stands, older than every channel, and nothing has been left out by anyone.
fn after_a_run(last: impl FnOnce(&mut ImportOptions)) -> Here {
    let mut here = fixture::here();
    let mut options = default_options(&here);
    last(&mut options);
    here.facts.last_options = Some(options);
    here.last_started_ms = Some(fixture::NOW_MS);
    here
}

#[tokio::test(start_paused = true)]
async fn a_run_that_made_no_channels_left_none_out() {
    let read = read_fixture().await;
    let lounge = |plan: &Plan| {
        plan.channels
            .iter()
            .find(|c| c.id == fixture::LOUNGE.to_string())
            .cloned()
            .unwrap()
    };
    // Channels off, so nothing is in the ledger, and it finished
    let here = after_a_run(|o| o.channels = false);
    assert!(default_choices(&read, &here).left_out.is_empty());
    assert!(!lounge(&build(&read, &here)).left_out);
    // Nor does an earlier run's ledger make it so
    let mut here = after_a_run(|o| o.channels = false);
    here.cursors.insert(fixture::GENERAL, 5);
    assert!(default_choices(&read, &here).left_out.is_empty());
    // A run that stopped ahead of its channels. Nothing here to go by but ids of things
    // that are not channels
    let mut here = after_a_run(|_| {});
    here.facts.unfinished = Some((1, G.to_string()));
    here.cursors.insert(read.emojis[0].id, 1);
    assert!(default_choices(&read, &here).left_out.is_empty());
    // Which says nothing of what the row is otherwise: messages start as on a first run
    assert_eq!(
        default_choices(&read, &here).messages_on,
        default_choices(&read, &fixture::here()).messages_on
    );

    // The controls: a channel in the ledger is what says a run made them
    let mut here = after_a_run(|_| {});
    here.cursors.insert(fixture::GENERAL, 5);
    assert!(default_choices(&read, &here)
        .left_out
        .contains(&fixture::LOUNGE));
    let row = lounge(&build(&read, &here));
    assert!(row.left_out);
    assert_eq!(row.left_out_why, "Left out last time.");
    // Stopped partway through them: it cannot tell the two apart, and says so
    here.facts.unfinished = Some((1, G.to_string()));
    let plan = build(&read, &here);
    let row = lounge(&plan);
    assert!(row.left_out);
    assert_eq!(
        row.left_out_why,
        "Left out last time, or the last run did not reach it."
    );
    let unfinished = plan.warnings.iter().find(|w| w.code == "unfinished");
    assert!(unfinished.unwrap().text.contains("left out"));
}

#[tokio::test(start_paused = true)]
async fn a_row_says_whether_an_earlier_run_made_it() {
    let read = read_fixture().await;
    let mut here = after_a_run(|_| {});
    here.cursors.insert(fixture::GENERAL, 0);
    let plan = build(&read, &here);
    let in_ledger = |id: u64| {
        plan.channels
            .iter()
            .find(|c| c.id == id.to_string())
            .unwrap()
            .in_ledger
    };
    assert!(in_ledger(fixture::GENERAL));
    assert!(!in_ledger(fixture::LOUNGE));
}

#[tokio::test(start_paused = true)]
async fn a_threads_name_keeps_all_that_fits() {
    let mut read = read_fixture().await;
    let here = fixture::here();
    let thread = read
        .threads
        .iter_mut()
        .find(|t| t.id == fixture::LOUNGE_THREAD)
        .unwrap();
    let name_of = |read: &Read, here: &Here| {
        let made = layout(read, here, &default_choices(read, here));
        made.threads_of(read, &Names::default())
            .into_iter()
            .find(|t| t.id == fixture::LOUNGE_THREAD)
            .unwrap()
            .name
    };
    thread.name = "é".repeat(100);
    assert_eq!(name_of(&read, &here).chars().count(), 100);
    let thread = read
        .threads
        .iter_mut()
        .find(|t| t.id == fixture::LOUNGE_THREAD)
        .unwrap();
    thread.name = format!("  \u{200b}{} ", "é".repeat(101));
    let name = name_of(&read, &here);
    assert_eq!(name.chars().count(), 100);
    assert!(name.starts_with('é'));
}

#[tokio::test(start_paused = true)]
async fn a_thread_is_read_with_who_started_it() {
    let read = read_fixture().await;
    let here = fixture::here();
    let made = layout(&read, &here, &default_choices(&read, &here));
    let names = made.names(&read, &here);
    let thread = |names: &Names| {
        made.threads_of(&read, names)
            .into_iter()
            .find(|t| t.id == fixture::LOUNGE_THREAD)
            .unwrap()
            .owner
    };
    const DAN: u64 = 1_190_000_000_000_001_001;
    // Nobody read as a member yet: an ex-member, as far as this knows
    assert_eq!(thread(&names), None);
    assert_eq!(thread(&Names::default()), Some(DAN));
}

#[tokio::test(start_paused = true)]
async fn a_channel_whose_history_was_closed_since_starts_off_on_a_delta() {
    let mut read = read_fixture().await;
    let mut here = fixture::here();
    for ch in read.channels.iter().filter(|c| c.comes_over()) {
        here.cursors.insert(ch.id, 5);
    }
    here.last_started_ms = Some(fixture::NOW_MS);
    // The control: the same channel with the same cursor, before anyone closed anything
    assert!(default_choices(&read, &here)
        .messages_on
        .contains(&fixture::LOUNGE));

    let lounge = read
        .channels
        .iter_mut()
        .find(|c| c.id == fixture::LOUNGE)
        .unwrap();
    lounge.permission_overwrites.push(model::Overwrite {
        id: G,
        kind: 0,
        allow: 0,
        deny: discord::READ_MESSAGE_HISTORY,
    });
    let choices = default_choices(&read, &here);
    assert!(!choices.messages_on.contains(&fixture::LOUNGE));
    assert!(!choices.left_out.contains(&fixture::LOUNGE));
    let plan = build(&read, &here);
    let row = plan
        .channels
        .iter()
        .find(|c| c.id == fixture::LOUNGE.to_string())
        .unwrap();
    assert!(row.see.open, "why the relay's refusal misses it");
    assert!(!row.messages_on);
    assert_eq!(
        row.messages_why,
        "Some could see it without reading its history."
    );
    // A neighbour keeps its tick, and a channel the operator turned off keeps its words
    assert!(choices.messages_on.contains(&fixture::GENERAL));
    here.cursors.insert(fixture::LOUNGE, 0);
    let plan = build(&read, &here);
    let row = plan
        .channels
        .iter()
        .find(|c| c.id == fixture::LOUNGE.to_string())
        .unwrap();
    assert_eq!(row.messages_why, "Off last time.");
}

/// How far a channel was read is the relay's word, and a private one's history takes the
/// operator's tick: naming a cursor must not give it.
#[tokio::test(start_paused = true)]
async fn a_private_channel_starts_off_whatever_the_relay_says_of_it() {
    let read = read_fixture().await;
    for cursor in [1, 5, i64::MAX as u64] {
        let mut here = fixture::here();
        here.cursors.insert(fixture::STAFF, cursor);
        here.cursors.insert(fixture::LOUNGE, cursor);
        let choices = default_choices(&read, &here);
        assert!(!choices.messages_on.contains(&fixture::STAFF), "{cursor}");
        let plan = build(&read, &here);
        let row = plan
            .channels
            .iter()
            .find(|c| c.id == fixture::STAFF.to_string())
            .unwrap();
        assert!(!row.messages_on, "{cursor}");
        assert_eq!(row.messages_why, row.private_why, "{cursor}");
        let made = layout(&read, &here, &choices);
        assert!(!planned(&made, fixture::STAFF).walk, "{cursor}");
        let threads = made.threads_of(&read, &Names::default());
        assert!(threads.iter().all(|t| t.parent != fixture::STAFF));
        // The controls: an open one starts on, and with the tick this one is walked
        assert!(choices.messages_on.contains(&fixture::LOUNGE), "{cursor}");
        let mut ticked = choices.clone();
        ticked.messages_on.insert(fixture::STAFF);
        let made = layout(&read, &here, &ticked);
        assert!(planned(&made, fixture::STAFF).walk, "{cursor}");
    }
}

#[tokio::test(start_paused = true)]
async fn messages_off_stays_off_on_a_delta() {
    let read = read_fixture().await;
    let mut here = fixture::here();
    for ch in read.channels.iter().filter(|c| c.comes_over()) {
        here.cursors.insert(ch.id, 5);
    }
    // In the ledger and never walked: off. Everything else was walked
    here.cursors.insert(fixture::GENERAL, 0);
    here.last_started_ms = Some(fixture::NOW_MS);
    let choices = default_choices(&read, &here);
    assert!(!choices.messages_on.contains(&fixture::GENERAL));
    assert!(!choices.left_out.contains(&fixture::GENERAL));
    let plan = build(&read, &here);
    let row = plan
        .channels
        .iter()
        .find(|c| c.id == fixture::GENERAL.to_string())
        .unwrap();
    assert!(!row.messages_on);
    assert_eq!(row.messages_why, "Off last time.");
    // The control: a neighbour that was walked stays on
    assert!(choices.messages_on.contains(&fixture::LOUNGE));
    // A private channel ticked last time starts off: its cursor is only the relay's word
    assert!(!choices.messages_on.contains(&fixture::STAFF));
    // Walked and found empty is `high` 1, which is not 0
    here.cursors.insert(fixture::GENERAL, 1);
    assert!(default_choices(&read, &here)
        .messages_on
        .contains(&fixture::GENERAL));
    // After a run that did not finish, it cannot tell the two apart, and says so
    here.cursors.insert(fixture::GENERAL, 0);
    here.facts.unfinished = Some((1, G.to_string()));
    let plan = build(&read, &here);
    let row = plan
        .channels
        .iter()
        .find(|c| c.id == fixture::GENERAL.to_string())
        .unwrap();
    assert!(!row.messages_on);
    assert!(
        row.messages_why.contains("did not reach it"),
        "{}",
        row.messages_why
    );
    assert!(plan.warnings.iter().any(|w| w.code == "unfinished"));
}

#[tokio::test(start_paused = true)]
async fn a_channel_made_since_the_last_run_comes() {
    let read = read_v2().await;
    let mut here = fixture::here();
    for ch in read.channels.iter().filter(|c| c.comes_over()) {
        if ch.id != fixture::NEW_ROOM && ch.id != fixture::NEW_PRIVATE {
            here.cursors.insert(ch.id, 5);
        }
    }
    here.last_started_ms = Some(fixture::NOW_MS);
    here.facts.last_options = Some(default_options(&here));
    let choices = default_choices(&read, &here);
    // New and on
    assert!(!choices.left_out.contains(&fixture::NEW_ROOM));
    assert!(choices.messages_on.contains(&fixture::NEW_ROOM));
    // New and private: it comes, and its history waits for the tick
    assert!(!choices.left_out.contains(&fixture::NEW_PRIVATE));
    assert!(!choices.messages_on.contains(&fixture::NEW_PRIVATE));
    // The control: the same id "made" before the last run reads as left out
    here.last_started_ms = Some(discord::snowflake_ms(fixture::NEW_ROOM as i64) + 1);
    assert!(default_choices(&read, &here)
        .left_out
        .contains(&fixture::NEW_ROOM));
}

#[tokio::test(start_paused = true)]
async fn a_channel_already_made_costs_no_room_and_keeps_its_name() {
    let read = read_fixture().await;
    let mut here = fixture::here();
    here.channels.push(("general".into(), true));
    here.cursors.insert(fixture::GENERAL, 5);
    let made = layout(&read, &here, &default_choices(&read, &here));
    assert_eq!(planned(&made, fixture::GENERAL).row.name, "general");
    assert!(planned(&made, fixture::GENERAL).in_ledger);
    // With no ledger row, the relay's `general` is a clash
    here.cursors.clear();
    let made = layout(&read, &here, &default_choices(&read, &here));
    assert_eq!(planned(&made, fixture::GENERAL).row.name, "general-2");
}

#[tokio::test(start_paused = true)]
async fn toggles_need_what_they_need() {
    let read = read_fixture().await;
    let here = fixture::here();
    let all = default_options(&here);
    let mut o = all.clone();
    o.channels = false;
    let e = effective(&o);
    assert!(!e.messages && !e.permissions && !e.threads && !e.pins && !e.reactions);
    let mut o = all.clone();
    o.messages = false;
    let e = effective(&o);
    assert!(!e.threads && !e.pins && !e.reactions);
    // The control: all on stays on, and others are left alone
    let e = effective(&all);
    assert!(e.messages && e.threads && e.pins && e.reactions && e.permissions);
    let mut o = all.clone();
    o.messages = false;
    assert!(effective(&o).channels && effective(&o).roles && effective(&o).permissions);
    // `layout` uses it: channels off, nothing at all
    let mut choices = default_choices(&read, &here);
    choices.options.channels = false;
    let made = layout(&read, &here, &choices);
    assert!(made.channels.is_empty() && made.categories.is_empty());
    assert!(made.threads_of(&read, &Names::default()).is_empty());
    // Messages off: channels, none walked
    let mut choices = default_choices(&read, &here);
    choices.options.messages = false;
    let made = layout(&read, &here, &choices);
    assert!(!made.channels.is_empty());
    assert!(made.channels.iter().all(|c| !c.walk));
    assert!(made.threads_of(&read, &Names::default()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_unticked_private_channels_threads_send_nothing() {
    let read = read_fixture().await;
    let here = fixture::here();
    let choices = default_choices(&read, &here);
    let made = layout(&read, &here, &choices);
    let parents: HashSet<u64> = made
        .threads_of(&read, &Names::default())
        .iter()
        .map(|t| t.parent)
        .collect();
    assert!(!parents.contains(&fixture::STAFF));
    // The control: tick it, and its thread comes
    let mut ticked = choices.clone();
    ticked.messages_on.insert(fixture::STAFF);
    let made = layout(&read, &here, &ticked);
    let parents: HashSet<u64> = made
        .threads_of(&read, &Names::default())
        .iter()
        .map(|t| t.parent)
        .collect();
    assert!(parents.contains(&fixture::STAFF));
    assert!(planned(&made, fixture::STAFF).walk);
    // A channel's messages-off covers its threads
    assert!(parents.contains(&fixture::LOUNGE));
    let mut off = choices.clone();
    off.messages_on.remove(&fixture::LOUNGE);
    let made = layout(&read, &here, &off);
    assert!(!made
        .threads_of(&read, &Names::default())
        .iter()
        .any(|t| t.parent == fixture::LOUNGE));
}

#[tokio::test(start_paused = true)]
async fn a_private_thread_is_counted_and_never_sent() {
    let read = read_fixture().await;
    let here = fixture::here();
    assert!(read.threads.iter().any(|t| t.kind == PRIVATE_THREAD));
    let made = layout(&read, &here, &default_choices(&read, &here));
    let ids: HashSet<u64> = made
        .threads_of(&read, &Names::default())
        .iter()
        .map(|t| t.id)
        .collect();
    assert!(!ids.contains(&fixture::PRIVATE_THREAD_ID));
    assert!(ids.contains(&fixture::LOUNGE_THREAD));
    assert!(!ids.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_category_of_only_what_was_left_out_does_not_come() {
    let read = read_fixture().await;
    let here = fixture::here();
    let mut choices = default_choices(&read, &here);
    let help: Vec<u64> = read
        .channels
        .iter()
        .filter(|c| c.parent_id == Some(fixture::HELP_CATEGORY))
        .map(|c| c.id)
        .collect();
    assert!(!help.is_empty());
    choices.left_out.extend(help);
    let made = layout(&read, &here, &choices);
    assert!(!made
        .categories
        .iter()
        .any(|c| c.dc_id == fixture::HELP_CATEGORY));
    // The control: its neighbour stays
    assert!(made.categories.iter().any(|c| c.dc_id == fixture::TALK));
}

#[tokio::test(start_paused = true)]
async fn a_full_relay_says_what_stays_out_and_walks_none_of_it() {
    let read = read_fixture().await;
    let mut here = fixture::here();
    // Room for a handful of rows and no more
    here.facts.channel_list_bytes = here.facts.channel_list_limit - 2048 - 300;
    let made = layout(&read, &here, &default_choices(&read, &here));
    assert!(!made.no_room.is_empty());
    assert!(made.no_room.iter().all(|id| made.left_out.contains(id)));
    assert!(made
        .channels
        .iter()
        .all(|c| !made.no_room.contains(&c.row.dc_id)));
    // Voice went first, so what is left is text
    assert!(made.channels.iter().all(|c| c.row.text));
    let plan = build(&read, &here);
    assert!(plan.warnings.iter().any(|w| w.code == "channels_no_room"));
    // Topics give way before channels do
    let mut here = fixture::here();
    here.facts.channel_list_bytes = here.facts.channel_list_limit - 2048 - 2000;
    let made = layout(&read, &here, &default_choices(&read, &here));
    assert!(made.no_room.is_empty(), "{:?}", made.no_room);
    assert!(made.clipped > 0);
    assert!(build(&read, &here)
        .warnings
        .iter()
        .any(|w| w.code == "topics_clipped"));
}

#[tokio::test(start_paused = true)]
async fn a_million_members_warn_and_stop_nothing() {
    let api = Api::with_gate(Arc::new(Mock::big(1_000_000, 5, 3, 3)), RateGate::new(7));
    let read = read(&api, BIG_GUILD).await.unwrap();
    let mut here = fixture::here();
    here.facts.max_users = 500;
    let plan = build(&read, &here);
    assert_eq!(plan.guild.members, 1_000_000);
    for code in [
        "member_list",
        "join_burst",
        "unmeasured",
        "max_users",
        "history_256",
        "pins_650",
        "intent_review",
    ] {
        assert!(plan.warnings.iter().any(|w| w.code == code), "no {code}");
    }
    // This is the no-member-cap test: all of that, and not one thing stops
    assert!(plan.blocks.is_empty(), "{:?}", plan.blocks);
    assert!(plan.channels.iter().all(|c| !c.left_out));
    // The control: a small server warns of none of them
    let api = Api::with_gate(Arc::new(Mock::big(10, 0, 1, 1)), RateGate::new(7));
    let small = build(
        &super::read(&api, BIG_GUILD).await.unwrap(),
        &fixture::here(),
    );
    assert!(!small
        .warnings
        .iter()
        .any(|w| w.code == "member_list" || w.code == "intent_review"));
    // The dry-run never lists members: that is what lets this hold
    assert!(!api
        .transport()
        .asked()
        .iter()
        .any(|p| p.ends_with("/members") || p.contains("/members?")));
}

#[tokio::test(start_paused = true)]
async fn a_plan_without_content_intent_blocks_messages_only() {
    let mut read = read_fixture().await;
    let here = fixture::here();
    read.app.flags = 1 << 15;
    let plan = build(&read, &here);
    let blocked: Vec<&str> = plan.blocks.iter().map(|b| b.toggle).collect();
    assert_eq!(blocked, ["messages"]);
    // Without the member list, members and anonymise go, and messages do not
    read.app.flags = 1 << 19;
    let blocked: Vec<&str> = build(&read, &here)
        .blocks
        .iter()
        .map(|b| b.toggle)
        .collect();
    assert_eq!(blocked, ["members", "anonymise"]);
    // With both, nothing
    read.app.flags = (1 << 15) | (1 << 19);
    assert!(build(&read, &here).blocks.is_empty());
    // The other form of each flag counts as much
    read.app.flags = (1 << 14) | (1 << 18);
    assert!(build(&read, &here).blocks.is_empty());
}

#[tokio::test(start_paused = true)]
async fn no_discord_sign_in_blocks_the_run() {
    let read = read_fixture().await;
    let mut here = fixture::here();
    here.facts.discord_sign_in = false;
    let blocked: Vec<String> = build(&read, &here)
        .blocks
        .iter()
        .map(|b| b.toggle.to_string())
        .collect();
    assert_eq!(blocked, ["run"]);
}

fn numbers_past_2_53(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Number(n) => {
            if n.as_u64().is_none_or(|n| n > SAFE_NUMBER) {
                found.push(n.to_string());
            }
        }
        Value::Array(list) => list.iter().for_each(|v| numbers_past_2_53(v, found)),
        Value::Object(map) => map.values().for_each(|v| numbers_past_2_53(v, found)),
        _ => {}
    }
}

#[tokio::test(start_paused = true)]
async fn ids_in_the_plan_are_strings() {
    let read = read_fixture().await;
    let json = serde_json::to_value(build(&read, &fixture::here())).unwrap();
    let mut found = Vec::new();
    numbers_past_2_53(&json, &mut found);
    assert!(found.is_empty(), "{found:?}");
    assert!(json["channels"][0]["id"].is_string());
    assert!(json["roles"][0]["id"].is_string());
    assert!(json["guild"]["id"].is_string());
    // The fixture's ids are past 2^53, so this looked at real ones
    const { assert!(G > SAFE_NUMBER) };
    // The control: the checker catches what a raw gate would have said
    let raw = serde_json::to_value(ImportGate::Roles(vec![G])).unwrap();
    let mut found = Vec::new();
    numbers_past_2_53(&raw, &mut found);
    assert_eq!(found, [G.to_string()]);
    // Numbers that could run away are held under it
    let mut read = read;
    read.counts.insert(fixture::GENERAL, u64::MAX);
    let json = serde_json::to_value(build(&read, &fixture::here())).unwrap();
    let mut found = Vec::new();
    numbers_past_2_53(&json, &mut found);
    assert!(found.is_empty(), "{found:?}");
}

#[tokio::test(start_paused = true)]
async fn choices_hold_ids_as_strings_there_and_back() {
    let read = read_fixture().await;
    let choices = default_choices(&read, &fixture::here());
    let json = serde_json::to_value(&choices).unwrap();
    let mut found = Vec::new();
    numbers_past_2_53(&json, &mut found);
    assert!(found.is_empty(), "{found:?}");
    assert!(json["messages_on"][0].is_string());
    let back: Choices = serde_json::from_value(json).unwrap();
    assert_eq!(back, choices);
    // Not an id: refused, rather than quietly reading as nothing
    let bad =
        serde_json::json!({ "options": choices.options, "left_out": ["x"], "messages_on": [] });
    assert!(serde_json::from_value::<Choices>(bad).is_err());
}

#[tokio::test(start_paused = true)]
async fn the_kept_report_names_nothing_left_out() {
    let read = read_fixture().await;
    let here = fixture::here();
    let mut choices = default_choices(&read, &here);
    choices.left_out.insert(fixture::AFTER_DARK);
    let made = layout(&read, &here, &choices);
    let mut report = made.report();
    // A channel left out as a run is ending
    report.notes.push(Note::kept(
        "skipped",
        Some(fixture::VAULT),
        "#vault: Discord refused it.".into(),
    ));
    report.left_out.insert(fixture::VAULT);
    report.counts.insert("messages".into(), 12);
    let kept = report.kept();
    let eva = fixture::EVA.to_string();
    // Who a rule named, a bot's role, a directory, and what was left out
    for never in [
        eva.as_str(),
        "VoIPC Importer",
        "directory",
        "after-dark",
        "#vault",
    ] {
        assert!(!kept.contains(never), "{never} in {kept}");
    }
    // The control: the end screen does name them
    let screen = report.end_screen().join("\n");
    for all in [eva.as_str(), "VoIPC Importer", "directory", "#vault"] {
        assert!(screen.contains(all), "{all} not on the screen");
    }
    // ... and the stored one is about what came
    let json: Value = serde_json::from_str(&kept).unwrap();
    assert_eq!(json["counts"]["messages"], 12);
    assert!(json["notes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n.as_str().unwrap().contains("@Muted")));
}

#[test]
fn the_kept_report_stays_under_its_limit() {
    let mut report = Report::default();
    for i in 0..1000 {
        // Quotes and newlines cost twice in JSON
        report.notes.push(Note::kept(
            if i % 2 == 0 { "lossy" } else { "over_16" },
            None,
            format!("{i} \"\n\u{1F389}").repeat(100),
        ));
    }
    let kept = report.kept();
    assert!(kept.len() <= REPORT_BYTES, "{}", kept.len());
    let json: Value = serde_json::from_str(&kept).unwrap();
    let notes = json["notes"].as_array().unwrap();
    assert!(notes.len() <= REPORT_NOTES + 2);
    let last: Vec<&str> = notes
        .iter()
        .rev()
        .take(2)
        .map(|n| n.as_str().unwrap())
        .collect();
    assert!(
        last.iter().any(|n| n.contains("more of this kind: lossy")),
        "{last:?}"
    );
    assert!(
        last.iter()
            .any(|n| n.contains("more of this kind: over_16")),
        "{last:?}"
    );
    // A character JSON writes as six bytes cannot pass it either
    let mut report = Report::default();
    for _ in 0..300 {
        report
            .notes
            .push(Note::kept("x", None, "\u{7}".repeat(NOTE_CHARS)));
    }
    assert!(report.kept().len() <= REPORT_BYTES);
    // A short one loses nothing
    let mut short = Report::default();
    short.notes.push(Note::kept("x", None, "one".into()));
    assert!(!short.kept().contains("more of this kind"));
}

#[tokio::test(start_paused = true)]
async fn only_the_move_post_writes() {
    let mock = Arc::new(fixture::mock());
    let api = Api::with_gate(mock.clone(), RateGate::new(7));
    open(&api).await.unwrap();
    read(&api, G).await.unwrap();
    assert!(mock.requests() > 10);
    assert_eq!(mock.non_gets(), 0);
    api.move_post(fixture::GENERAL, "We are moving.", false)
        .await
        .unwrap();
    assert_eq!(mock.non_gets(), 1);
    assert_eq!(mock.posted().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn opening_says_what_a_token_can_reach() {
    let api = Api::with_gate(Arc::new(fixture::mock()), RateGate::new(7));
    let opening = open(&api).await.unwrap();
    assert!(opening.member_intent && opening.content_intent);
    assert!(opening
        .invite
        .starts_with("https://discord.com/oauth2/authorize?client_id="));
    assert!(opening.invite.ends_with("&scope=bot&permissions=8"));
    assert_eq!(opening.guilds[0].id, G.to_string());
    assert!(opening.guilds[0].admin);
    // A dead token stops it, and says so
    let mock = Arc::new(fixture::mock());
    mock.script(crate::mock::Scripted::new("/users/@me", 1, 401, &[], "{}"));
    let api = Api::with_gate(mock, RateGate::new(7));
    assert!(open(&api).await.unwrap_err().contains("token"));
}

#[tokio::test(start_paused = true)]
async fn a_list_it_cannot_have_is_noted_and_the_rest_comes() {
    let mock = Arc::new(fixture::mock());
    mock.script(
        crate::mock::Scripted::new(&format!("/guilds/{G}/bans"), 1, 403, &[], "{}").always(),
    );
    mock.script(
        crate::mock::Scripted::new(
            &format!("/guilds/{G}/roles/member-counts"),
            1,
            403,
            &[],
            "{}",
        )
        .always(),
    );
    let api = Api::with_gate(mock.clone(), RateGate::new(7));
    let read = read(&api, G).await.unwrap();
    assert!(read.bans.is_empty());
    assert!(read.notes.iter().any(|n| n.text.contains("bans")));
    // Discord would not say who has what: every role counts, and no gate lost them
    assert_eq!(read.role_counts, None);
    let plan = build(&read, &fixture::here());
    assert!(by_name(&plan, "staff").see.roles.len() >= 2);
    // The server itself is not something to go on without
    let mock = Arc::new(fixture::mock());
    mock.script(
        crate::mock::Scripted::new(&format!("/guilds/{G}/channels"), 1, 403, &[], "{}").always(),
    );
    let api = Api::with_gate(mock, RateGate::new(7));
    assert!(super::read(&api, G)
        .await
        .err()
        .unwrap()
        .contains("channels"));
}

#[tokio::test(start_paused = true)]
async fn a_count_not_indexed_waits_once_then_stays_unknown() {
    let mock = Arc::new(fixture::mock());
    // Never done indexing
    mock.script(
        crate::mock::Scripted::new(
            &format!("/guilds/{G}/messages/search?channel_id={}", fixture::GENERAL),
            1,
            202,
            &[],
            r#"{"message":"Index not yet available. Try again later","code":110000,"retry_after":2}"#,
        )
        .always(),
    );
    let api = Api::with_gate(mock.clone(), RateGate::new(7));
    let started = Instant::now();
    let read = read(&api, G).await.unwrap();
    assert!(started.elapsed() >= Duration::from_secs(2));
    assert_eq!(read.counts.get(&fixture::GENERAL), None);
    let asked = mock
        .asked()
        .iter()
        .filter(|p| p.contains("search") && p.contains(&fixture::GENERAL.to_string()))
        .count();
    assert_eq!(asked, 2);
    assert!(read.counts.contains_key(&fixture::LOUNGE));
    // search.json's own: one 202, and then a number
    assert_eq!(read.counts.get(&fixture::NEWS), Some(&40));
    // Unknown shows as such, and the estimate says it is a floor
    let plan = build(&read, &fixture::here());
    assert_eq!(by_name(&plan, "general").messages, None);
    assert!(plan.estimate.at_least);
}

#[tokio::test(start_paused = true)]
async fn counting_stops_at_its_budget() {
    let mock = Arc::new(fixture::mock());
    // The first count takes all the time there is
    let slow = format!(
        "/guilds/{G}/messages/search?channel_id={}",
        fixture::GENERAL
    );
    mock.script(crate::mock::Scripted::new(
        &slow,
        1,
        429,
        &[("retry-after", "125")],
        "{}",
    ));
    let api = Api::with_gate(mock.clone(), RateGate::new(7));
    let read = read(&api, G).await.unwrap();
    // That one came in the end, and nothing after it was asked
    assert!(read.counts.contains_key(&fixture::GENERAL));
    assert!(!read.counts.contains_key(&fixture::LOUNGE));
    let plan = build(&read, &fixture::here());
    assert!(plan.estimate.at_least);
}

#[tokio::test(start_paused = true)]
async fn the_estimate_goes_by_discords_own_pace_and_by_the_database() {
    let mut read = read_fixture().await;
    // 5 requests in a 1 s window, four walkers
    assert_eq!(read.pace, Some(20.0));
    assert!(read.mean_body.is_some());
    read.counts.clear();
    read.threads.clear();
    read.counts.insert(fixture::GENERAL, 1_000_000);
    read.mean_body = Some(100);
    let channels = read.channels.len() as u64;
    let mut here = fixture::here();
    let sqlite = build(&read, &here).estimate;
    assert_eq!(sqlite.messages, 1_000_000);
    assert_eq!(sqlite.bytes, 1_000_000 * (108 + 100));
    assert_eq!(sqlite.requests, 10_000 + channels);
    assert_eq!(sqlite.secs_low, (10_000 + channels).div_ceil(20));
    assert_eq!(sqlite.secs_high, sqlite.secs_low * 2);
    here.facts.backup_here = false;
    assert_eq!(build(&read, &here).estimate.bytes, 1_000_000 * (189 + 100));
    // Nothing is counted for what stays off
    let mut off = default_choices(&read, &here);
    off.messages_on.remove(&fixture::GENERAL);
    let made = layout(&read, &here, &off);
    assert_eq!(estimate(&read, &here, &made).messages, 0);
}

#[tokio::test(start_paused = true)]
async fn the_warnings_are_the_tables() {
    let mut read = read_fixture().await;
    let mut here = fixture::here();
    let codes = |read: &Read, here: &Here| -> Vec<&'static str> {
        build(read, here).warnings.iter().map(|w| w.code).collect()
    };
    assert!(codes(&read, &here).contains(&"disk"));
    assert!(codes(&read, &here).contains(&"registration"));
    here.facts.backup_here = false;
    here.facts.takes_guests = true;
    here.facts.accounts = 3;
    here.facts.cloud = false;
    here.facts.emotes = 399;
    here.facts.categories = 199;
    let got = codes(&read, &here);
    for code in [
        "postgres",
        "guests",
        "accounts_here",
        "cloud_off",
        "emotes",
        "categories",
        "lossy",
    ] {
        assert!(got.contains(&code), "no {code} in {got:?}");
    }
    // Not an admin: red, and Run stays possible
    read.bot_roles.clear();
    let plan = build(&read, &here);
    let warn = plan
        .warnings
        .iter()
        .find(|w| w.code == "not_admin")
        .unwrap();
    assert_eq!(warn.level, Level::Red);
    assert!(plan.blocks.is_empty());
    // The control: nothing of the kind on a plain relay with a plain bot
    let read = read_fixture().await;
    let got = codes(&read, &fixture::here());
    for code in [
        "postgres",
        "guests",
        "accounts_here",
        "cloud_off",
        "emotes",
        "categories",
        "not_admin",
    ] {
        assert!(!got.contains(&code), "{code} in {got:?}");
    }
    // Too many roles for one group list
    let mut read = read;
    let role = read.roles[3].clone();
    assert!(!role.managed);
    for i in 0..250 {
        read.roles.push(Role {
            id: 7000 + i,
            permissions: discord::KICK_MEMBERS,
            ..role.clone()
        });
    }
    assert!(codes(&read, &fixture::here()).contains(&"groups"));
}

#[tokio::test(start_paused = true)]
async fn the_emotes_come_in_discords_order_until_there_is_no_room() {
    let read = read_fixture().await;
    let mut here = fixture::here();
    let made = layout(&read, &here, &default_choices(&read, &here));
    let names: Vec<&str> = made.emotes.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "pog",
            "party_blob",
            "cool_emote",
            "old_one",
            "wave",
            "dance"
        ]
    );
    assert!(made.emotes[4].sticker && !made.emotes[0].sticker);
    // A Lottie sticker is said, and does not come
    assert!(made
        .report()
        .end_screen()
        .iter()
        .any(|n| n.contains("Lottie")));
    // A name the relay has takes a number
    here.emote_names.push("pog".into());
    let made = layout(&read, &here, &default_choices(&read, &here));
    assert_eq!(made.emotes[0].name, "pog_2");
    // Room for two
    here.facts.emotes = MAX_EMOTES as u32 - 2;
    let made = layout(&read, &here, &default_choices(&read, &here));
    assert_eq!(made.emotes.len(), 2);
    assert!(made
        .report()
        .end_screen()
        .iter()
        .any(|n| n.contains("did not fit")));
    // One an earlier run made, or that was removed by hand, is not fetched again
    let mut here = fixture::here();
    here.cursors.insert(made.emotes[0].id, 1);
    let again = layout(&read, &here, &default_choices(&read, &here));
    assert!(!again.emotes.iter().any(|e| e.id == made.emotes[0].id));
    // The toggle
    let mut choices = default_choices(&read, &here);
    choices.options.emotes = false;
    assert!(layout(&read, &here, &choices).emotes.is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_toggles_start_as_last_time_and_the_tick_is_given_again() {
    let mut here = fixture::here();
    assert!(default_options(&here).messages);
    assert!(!default_options(&here).acknowledged);
    let mut last = default_options(&here);
    last.bans = false;
    last.acknowledged = true;
    last.anonymise = false;
    here.facts.last_options = Some(last);
    let options = default_options(&here);
    assert!(!options.bans);
    assert!(!options.acknowledged);
    // Of them only this lowers someone else's privacy, on the relay's word
    assert!(options.anonymise);
}

#[tokio::test(start_paused = true)]
async fn archived_threads_walk_every_page_and_stop_where_a_delta_says() {
    let api = Api::with_gate(Arc::new(fixture::mock()), RateGate::new(7));
    let all = archived_threads(&api, fixture::LOUNGE, None).await.unwrap();
    assert!(all.len() >= 2);
    let stamps: Vec<String> = all
        .iter()
        .map(|t| {
            t.thread_metadata
                .as_ref()
                .unwrap()
                .archive_timestamp
                .clone()
        })
        .collect();
    assert!(stamps.windows(2).all(|w| w[0] >= w[1]), "{stamps:?}");
    // Past the floor, nothing older is read
    let some = archived_threads(&api, fixture::LOUNGE, Some(&stamps[0]))
        .await
        .unwrap();
    assert_eq!(some.len(), 1);
    // A page that goes nowhere ends the walk: it would ask the same thing for ever
    let mock = Arc::new(fixture::mock());
    let same = r#"{"threads":[{"id":"1","type":11,"thread_metadata":{"archive_timestamp":"2024-01-01T00:00:00+00:00"}}],"has_more":true}"#;
    mock.script(crate::mock::Scripted::new("/channels/1/threads", 1, 200, &[], same).always());
    let api = Api::with_gate(mock.clone(), RateGate::new(7));
    let got = archived_threads(&api, 1, None).await.unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(mock.requests(), 2);
}

#[tokio::test(start_paused = true)]
async fn all_the_bans_come_a_page_at_a_time() {
    let mock = Arc::new(Mock::big(0, 2500, 0, 0));
    let api = Api::with_gate(mock.clone(), RateGate::new(7));
    let bans = all_bans(&api, BIG_GUILD).await.unwrap();
    assert_eq!(bans.len(), 2500);
    assert_eq!(mock.requests(), 4);
    let unique: HashSet<u64> = bans.iter().map(|b| b.user.id).collect();
    assert_eq!(unique.len(), 2500);
}

#[tokio::test(start_paused = true)]
async fn a_rate_scripted_dry_run_gets_the_same_plan() {
    let quiet = read_fixture().await;
    let mock = Arc::new(fixture::mock());
    mock.use_rate_script();
    let api = Api::with_gate(mock.clone(), RateGate::new(7));
    let started = Instant::now();
    let bumpy = read(&api, G).await.unwrap();
    // It was told to wait, and did
    assert!(started.elapsed() >= Duration::from_secs(2));
    let plan = |r: &Read| serde_json::to_string(&build(r, &fixture::here())).unwrap();
    assert_eq!(plan(&quiet), plan(&bumpy));
    // The script did fire: more asked than a quiet run does
    let quiet_mock = Arc::new(fixture::mock());
    let api = Api::with_gate(quiet_mock.clone(), RateGate::new(7));
    read_after(&api).await;
    assert!(mock.requests() > quiet_mock.requests());
}

/// The app runs these on its own task, which can move between threads.
#[test]
fn a_dry_run_can_move_between_threads() {
    fn sends<T: Send>(_: &T) {}
    fn shares<T: Send + Sync>() {}
    let api = Api::with_gate(Arc::new(Mock::big(0, 0, 0, 0)), RateGate::new(7));
    sends(&open(&api));
    sends(&read(&api, G));
    sends(&archived_threads(&api, 1, None));
    sends(&api.move_post(1, "", false));
    shares::<Api<Arc<Mock>>>();
    shares::<Read>();
    shares::<Layout>();
}

async fn read_after<T: Transport>(api: &Api<T>) {
    read(api, G).await.unwrap();
}

/// `plan.json` is what the wizard's selftest shows, so it must be what the code says
/// of the fixture. `VOIPC_WRITE_PLAN=1` writes it.
#[tokio::test(start_paused = true)]
async fn the_wizards_plan_is_what_the_fixture_gives() {
    let read = read_fixture().await;
    let plan = serde_json::to_string_pretty(&build(&read, &fixture::here())).unwrap() + "\n";
    fixture::check_plan_json(&plan);
}
