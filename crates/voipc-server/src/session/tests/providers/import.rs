//! The move from Discord: a run on the relay, and the accounts it makes. The fixtures every
//! topic shares live here; each topic is a child module.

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
    let rename = format!("UPDATE acct_users SET username = '{name}' WHERE username = '{stand_in}'");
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

// ── The wait ──

fn joined(dc_id: u64, name: &str, ago: i64, roles: &[u64]) -> ImportMember {
    ImportMember {
        joined_at: l4f_accounts::util::now() - ago,
        ..member(dc_id, name, roles)
    }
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
    crate::accounts::db::archive::load(relay_of(state))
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
    let ServerMessage::Account(r) = c.expect("the archive's answer", archive_answer).await else {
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

async fn page(c: &mut Client, channel_id: ChannelId, before: &str) -> (Vec<ArchiveRow>, String) {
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
        joined(m) || matches!(m, ServerMessage::UserList { channel_id: c, .. } if *c == channel_id)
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
    crate::accounts::archive::worker::tidy(state, relay_of(state))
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

// ── A ban's removal ──

fn at_ms(ms: i64) -> u64 {
    discord::snowflake_floor(ms) as u64
}

fn now_ms() -> i64 {
    l4f_accounts::util::now() * 1000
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

// ── What the review of the move found ──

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
    let q =
        format!("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders WHERE dc_id = {dc_id}");
    count(state, &q).await == 1
}

fn owned(id: u64, parent: u64, owner: u64, name: &str, replies: u32) -> ImportThread {
    ImportThread {
        owner: Some(owner),
        ..a_thread(id, parent, name, replies)
    }
}

// ── A whole run: the real driver, a stand-in Discord, a real relay ──

mod whole;

mod accounts;
mod ban_removal;
mod channels;
mod claiming;
mod dashboard;
mod expiry;
mod filing;
mod leaving;
mod left_out;
mod lifetime;
mod operator;
mod own_rows;
mod power;
mod private;
mod reading;
mod reset;
mod run;
mod search;
mod undo;
mod upgrade;
mod wait;
