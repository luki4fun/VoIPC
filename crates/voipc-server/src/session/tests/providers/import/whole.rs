//! A whole run: the real driver (voipc-import), a stand-in Discord, a real relay.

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

fn files_in(root: &std::path::Path, dir: &std::path::Path, out: &mut BTreeMap<String, Vec<u8>>) {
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
    let root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testkit/6-mock-discord");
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
    fn call(&mut self, step: AdminOp) -> impl Future<Output = Result<AdminReply, Stop>> + Send {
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
    fn add(&mut self, emote: &PlannedEmote) -> impl Future<Output = Result<String, String>> + Send {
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
    let q = format!("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive WHERE channel = {channel}");
    count(state, &q).await
}

async fn rows_by(state: &ServerState, author: u64) -> i64 {
    let q =
        format!("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive WHERE author_dc_id = {author}");
    count(state, &q).await
}

/// Which rows there are, whichever order they came in.
async fn fingerprint(state: &ServerState) -> (i64, i64) {
    let sum = "SELECT CAST(SUM(dc_id % 1000003 + channel % 1009 + thread % 1013) AS BIGINT) \
                           FROM voipc_archive";
    (rows_here(state).await, count(state, sum).await)
}

async fn placeholder_of(state: &ServerState, dc_id: u64) -> bool {
    let q =
        format!("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders WHERE dc_id = {dc_id}");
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
    let banned = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders WHERE banned = TRUE";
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
    let runs = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports WHERE finished_at IS NOT NULL";
    assert_eq!(count(&state, runs).await, 1);
    let report = stored_report(&mut s.ann, ran.run).await;
    let said: serde_json::Value = serde_json::from_str(&report).unwrap();
    // A thread's root row is the message it started from, for two of them
    let told =
        said["counts"]["messages"].as_i64().unwrap() + said["counts"]["threads"].as_i64().unwrap();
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
    let unfinished = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports WHERE finished_at IS NULL";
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
    assert_eq!(name_of_row(&hook), (None, "Deploy bot (webhook)"));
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
