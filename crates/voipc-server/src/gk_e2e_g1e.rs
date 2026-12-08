//! End-to-end group-key scenarios added by fix w2 (1.14.0-rc.2, the Windows device lane's
//! g1e): "Help hold keys for text channels" switched off on a channel's only desktop
//! keyholder. The relay's real accounts + `gk` code driven by the clients' real
//! `voipc_crypto::group_state` and `sync` code; the harness is `gk_e2e_j10b.rs`'s (copied: its
//! items are private to that file), with each page's platform chosen, and the live posts each
//! one opens kept (`GkOut.posts`).
//!
//! The lane: the app (account `sola`, a desktop, the only keyholder of #general) and a browser
//! account (`webd`) are in the channel. The app switches "Help hold keys" off: it resigns, then
//! takes its offer back. A desktop that offers no more is no volunteer, so the browser may hold
//! the keys as the last resort (§5.6); but the relay counted an entry online only while its
//! session volunteered, so the app's entry was offline at once, nothing online could sign the
//! browser's promotion or the app's removal, and no due went anywhere: a newcomer's post waited
//! ("#general's keys are late") until the switch went on again.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use l4f_accounts::model::{AccountId, NewUser};
use l4f_accounts::store::Store;
use voipc_crypto::account::{SignedIn, Vault};
use voipc_crypto::envelope::{envelope, open_envelope};
use voipc_crypto::group_key::{GroupKind, MemberId};
use voipc_crypto::group_state::{
    GkCtx, GkEvent, GkOut, GkStart, GkTrack, GroupKeying, MemoryPins, Platform, VaultFloor,
};
use voipc_crypto::log::LogKey;
use voipc_crypto::sync::{AccountSync, LogMemory, Prefs, ITEM_LOGKEY};
use voipc_crypto::{generate_identity_key_pair, IdentityKeyPair, SignalStores};
use voipc_protocol::codec::PROTOCOL_VERSION;
use voipc_protocol::gk::{refused_what, GkMember};
use voipc_protocol::messages::{AccountRequest, ClientMessage, ServerMessage};
use voipc_protocol::types::{ChannelId, GroupLoad, UserId, VaultBlob};

use super::gk_e2e_tests::{account_session, drop_db, scratch_db, show, tracing_on};
use crate::config::{AccountsConfig, AccountsMode, ServerConfig};
use crate::settings::ServerSettings;
use crate::state::ServerState;
use voipc_relay_control::{ControlRx, ControlTx};
use voipc_relay_rate::RateLimiter;

const CHAN: ChannelId = 14;
const CONV: &str = "c:g1egeneral";
/// A second text channel, followed only where a scene tracks it (`World::chans`, `track`).
const CHAN2: ChannelId = 15;
const CONV2: &str = "c:g1esecond";

fn raw(ik: &IdentityKeyPair) -> [u8; 32] {
    ik.public_key().public_key_bytes().try_into().unwrap()
}

/// One account's app or browser page on one connection.
struct Person {
    name: String,
    a: [u8; 16],
    signed: SignedIn,
    sid: UserId,
    sync: AccountSync,
    keying: GroupKeying,
    st: SignalStores,
    pins: MemoryPins,
    out: VecDeque<ClientMessage>,
    /// The live posts it opened, their texts.
    opened: Vec<String>,
    /// The `KeyholdResign`s it sent.
    resigns: usize,
    /// The offers (`KeyholdVolunteer{on: true}`) it sent.
    offers: usize,
    /// What the group key told it (`gk-state`, the keyholder set and the rest).
    events: Vec<GkEvent>,
}

impl Person {
    /// One `GkOut`, and what its builds make: each job run to its end, its commit parts and
    /// pages handed out as `next_frame` gives them.
    fn took(&mut self, out: GkOut, now: u64) {
        let mut outs = vec![out];
        while let Some(out) = outs.pop() {
            self.opened
                .extend(out.posts.iter().map(|p| open_envelope(&p.envelope).text));
            self.events.extend(out.events);
            self.out.extend(out.send);
            if !out.vault_floors.is_empty() {
                let put = self.sync.gk_put_floors(out.vault_floors);
                self.out.extend(put);
            }
            if !out.self_rows.is_empty() {
                let rows = self.sync.gk_self_rows(out.self_rows);
                self.out.extend(rows);
            }
            if out.seat_keys_wanted {
                let again = self.sync.seat_keys_wanted();
                self.out.extend(again);
            }
            while let Some(mut job) = self.keying.take_build() {
                let b = loop {
                    if let Some(b) = job.step(Duration::from_millis(8)) {
                        break b;
                    }
                };
                let c = GkCtx {
                    pins: &mut self.pins,
                    now,
                };
                outs.push(self.keying.built(b, c));
            }
        }
        while let Some(m) = self.keying.next_frame(now, false) {
            self.out.push_back(m);
        }
    }

    fn frame(&mut self, f: &ServerMessage, now: u64) {
        if tracing_on() {
            eprintln!("[{now}] {} {} <- {}", self.name, self.sid, show(f));
        }
        match f {
            ServerMessage::Account(r) => {
                if let Some((out, _)) = self.sync.on_reply(r) {
                    self.out.extend(out);
                }
            }
            ServerMessage::EpochReseated { n, left } => {
                let out = self.sync.gk_reseated(*n, *left);
                self.out.extend(out);
            }
            ServerMessage::EpochPostTaken { .. } => {}
            f => {
                let c = GkCtx {
                    pins: &mut self.pins,
                    now,
                };
                let out = self.keying.frame(&mut self.st, f, c);
                self.took(out, now);
            }
        }
    }

    fn tick(&mut self, now: u64) {
        let (out, _) = self.sync.tick();
        self.out.extend(out);
        let c = GkCtx {
            pins: &mut self.pins,
            now,
        };
        let out = self.keying.tick(&mut self.st, c);
        self.took(out, now);
    }

    /// The head epoch it holds `CK` of.
    fn epoch(&self) -> Option<u32> {
        self.keying.current_epoch(CONV).map(|e| e.epoch)
    }

    /// A live post in the channel: it goes now, or waits for its keys.
    fn post(&mut self, id: u8, text: &str, now: u64) {
        let env = envelope(&format!("g1e-{id}"), text, None);
        let c = GkCtx {
            pins: &mut self.pins,
            now,
        };
        let out = self.keying.post(&mut self.st, CHAN, [id; 16], &env, c);
        self.took(out, now);
    }

    /// The keyholder set it was told last ("Keys held by …" in the member list).
    fn told_holders(&self) -> Option<Vec<Option<MemberId>>> {
        self.events.iter().rev().find_map(|e| match e {
            GkEvent::Keyholders { holders, .. } => Some(holders.clone()),
            _ => None,
        })
    }
}

/// A relay with accounts, the group key on, and text channel `CHAN` keeping log `CONV`.
async fn hall(db: &Store) -> Arc<ServerState> {
    let cfg = AccountsConfig {
        mode: AccountsMode::Optional,
        ..Default::default()
    };
    let relay = crate::accounts::Relay::open_with(&cfg, db.clone(), &[9u8; 32])
        .await
        .unwrap();
    let mut state = ServerState::new(
        &ServerConfig {
            group_key: true,
            ..Default::default()
        },
        ServerSettings::default(),
        vec![],
        "test-admin-token".into(),
    );
    state.accounts = Some(Arc::new(relay));
    let state = Arc::new(state);
    crate::startup::gk_switch(&state, db, true).await.unwrap();
    for (chan, conv) in [(CHAN, CONV), (CHAN2, CONV2)] {
        crate::state::test_support::put_in_channel(&state, chan, &[]).await;
        let mut channels = state.channels.write().await;
        let c = channels.get_mut(&chan).unwrap();
        c.info.text = true;
        c.info.log = conv.into();
        c.log_conv = conv.into();
    }
    state
}

/// A future's output if it is ready at its first poll (`gk_e2e_j8h.rs` `now_or_never`).
fn now_or_never<F: std::future::Future>(f: F) -> Option<F::Output> {
    let mut f = std::pin::pin!(tokio::task::unconstrained(f));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    match std::future::Future::poll(f.as_mut(), &mut cx) {
        std::task::Poll::Ready(v) => Some(v),
        std::task::Poll::Pending => None,
    }
}

/// The relay and the accounts' apps and pages. No keyholder of its own.
struct World {
    state: Arc<ServerState>,
    file: std::path::PathBuf,
    queues: std::collections::HashMap<UserId, (ControlTx, Option<ControlRx>)>,
    people: Vec<Person>,
    followers: Vec<UserId>,
    last_tick: u64,
    /// The text channels each start tracks (`CHAN` alone unless a scene says).
    chans: Vec<(ChannelId, &'static str)>,
}

impl Drop for World {
    fn drop(&mut self) {
        drop_db(&self.file);
    }
}

impl World {
    async fn new() -> World {
        let _ = tracing_on();
        let (db, file) = scratch_db().await;
        let state = hall(&db).await;
        World {
            state,
            file,
            queues: Default::default(),
            people: vec![],
            followers: vec![],
            last_tick: 0,
            chans: vec![(CHAN, CONV)],
        }
    }

    fn relay(&self) -> &crate::accounts::Relay {
        self.state.accounts.as_ref().unwrap()
    }

    fn now(&self) -> u64 {
        self.state.gk.now()
    }

    fn load(&self) -> Option<GroupLoad> {
        self.load_in(CHAN)
    }

    fn load_in(&self, chan: ChannelId) -> Option<GroupLoad> {
        self.state
            .gk
            .stats()
            .into_iter()
            .find(|g| g.channel_id == chan)
    }

    /// `(keyholders, keyholders_online)` of the group.
    fn holders(&self) -> (u32, u32) {
        self.holders_in(CHAN)
    }

    fn holders_in(&self, chan: ChannelId) -> (u32, u32) {
        self.load_in(chan)
            .map_or((0, 0), |l| (l.keyholders, l.keyholders_online))
    }

    /// The sessions online for a keyholder entry of `conv` as the relay's last turn there
    /// left them (the Load row's count lags a turn: a group no turn reaches after a `Leave`
    /// shows the session gone as online still).
    fn online(&self, conv: &str) -> usize {
        self.state.gk.online_for_test(conv)
    }

    /// A connection in the channel, signed in to `account`.
    async fn session(&mut self, ik: &IdentityKeyPair, account: [u8; 16]) -> UserId {
        let (uid, sid) = crate::state::test_support::add_user(
            &self.state,
            &format!("u{}", rand::random::<u32>()),
        );
        let (tx, rx) = voipc_relay_control::control_queue(Arc::default());
        {
            let mut s = self.state.sessions.get_mut(&sid).unwrap();
            s.identity_key = Some([&[0x05u8][..], &raw(ik)].concat());
            s.control_tx = tx.clone();
            s.account_rate = RateLimiter::new(10_000.0, 10_000.0);
            s.log_read_rate = RateLimiter::new(10_000.0, 10_000.0);
            s.account = Some(account_session(account));
        }
        self.state.account_sessions.insert(account, sid);
        crate::state::test_support::put_in_channel(&self.state, CHAN, &[(uid, sid)]).await;
        self.state.gk.on_connect(sid, tx.clone());
        self.queues.insert(sid, (tx, Some(rx)));
        sid
    }

    async fn drain(&mut self, sid: UserId) -> Vec<ServerMessage> {
        let mut got = vec![];
        let Some((_, Some(rx))) = self.queues.get_mut(&sid) else {
            return got;
        };
        while let Some(Some(b)) = now_or_never(rx.recv()) {
            got.push(voipc_protocol::codec::decode_server_msg(&b[4..]).unwrap());
        }
        got
    }

    /// What a session sends, where session.rs hands it; a live post goes to every other
    /// follower as session.rs fans it out.
    async fn send(&mut self, sid: UserId, msg: ClientMessage) {
        let tx = self.queues[&sid].0.clone();
        match msg {
            ClientMessage::Account(req) => {
                crate::accounts::handle_request(&self.state, sid, req, &tx)
                    .await
                    .unwrap();
            }
            ClientMessage::EpochPost {
                channel_id,
                group,
                gen,
                epoch,
                blob,
                ciphertext,
            } => {
                let checked = self
                    .state
                    .gk
                    .post_check(sid, &group, gen, epoch, blob.clone())
                    .await;
                let account = self.people.iter().find(|p| p.sid == sid).map(|p| p.a);
                if let Err(why) = checked {
                    let refused = ServerMessage::EpochRefused {
                        group,
                        what: refused_what::POST,
                        why,
                        detail: String::new(),
                    };
                    let _ = voipc_relay_control::send_msg(&tx, &refused);
                    return;
                }
                let taken = (
                    group.clone(),
                    voipc_crypto::group_key::wire::post_digest(&ciphertext),
                );
                let msg = ServerMessage::EpochPostIn {
                    channel_id,
                    group,
                    gen,
                    epoch,
                    user_id: sid,
                    username: format!("u{sid}"),
                    account,
                    is_admin: false,
                    is_moderator: false,
                    writer: account.map_or(GkMember::Conn(sid), GkMember::Account),
                    blob,
                    ciphertext,
                    timestamp: self.now(),
                };
                for f in self.followers.clone() {
                    if f != sid {
                        let _ = voipc_relay_control::send_msg(&self.queues[&f].0, &msg);
                    }
                }
                crate::session::post_taken(&tx, taken);
            }
            m => self.state.gk.handle(&self.state, sid, m, &tx).await,
        }
    }

    /// A new account, its `platform` app or page signed in with "Help hold keys" on (the
    /// default): its seat keys made and published, the channel tracked and its log kept.
    async fn person(&mut self, name: &str, platform: Platform) -> usize {
        let id = AccountId::new();
        self.relay()
            .store()
            .create_user(
                &NewUser {
                    id,
                    username: name.into(),
                    display_name: name.into(),
                    email_pending: None,
                    password_hash: None,
                    created_at: l4f_accounts::util::now(),
                },
                None,
            )
            .await
            .unwrap();
        let identity = generate_identity_key_pair();
        self.relay()
            .set_identity(id, &identity.public_key().serialize())
            .await
            .unwrap();
        let logkey = LogKey::generate();
        let vault = Vault::create(self.relay().relay_id, name);
        let blobs = vec![VaultBlob {
            version: 1,
            ..vault.seal_item(ITEM_LOGKEY, 1, &logkey.to_bytes())
        }];
        let signed = SignedIn {
            relay_id: self.relay().relay_id,
            name: name.into(),
            vault,
            identity,
            recovery: None,
            binding: None,
            keyed: false,
            login_key: None,
            blobs,
        };
        let publish = ClientMessage::Account(AccountRequest::LogKeyPublish {
            logkey: logkey.public().to_vec(),
            sig: logkey.endorse(&identity).to_vec(),
        });
        let sid = self.session(&signed.identity, id.0).await;
        let (mut sync, first) = AccountSync::start(&signed, id.0, LogMemory::default(), false);
        sync.set_protocol(PROTOCOL_VERSION);
        let mut out: VecDeque<ClientMessage> = sync.pins_first().into_iter().collect();
        out.extend(first);
        out.extend(sync.set_prefs(Prefs {
            cloud: true,
            asked: true,
        }));
        out.extend(sync.gk_on(true));
        self.people.push(Person {
            name: name.into(),
            a: id.0,
            st: SignalStores::new(&signed.identity, sid),
            signed,
            sid,
            sync,
            keying: GroupKeying::default(),
            pins: MemoryPins::default(),
            out,
            opened: vec![],
            resigns: 0,
            offers: 0,
            events: vec![],
        });
        let i = self.people.len() - 1;
        self.send(sid, publish).await;
        let _ = self.drain(sid).await;
        self.start(i, platform).await;
        i
    }

    /// Its group key starts ("Help hold keys" on: it volunteers), with the seat keys its
    /// `AccountSync` publishes; it tracks the channel with the vault's floor and keeps its log.
    async fn start(&mut self, i: usize, platform: Platform) {
        self.start_with(i, platform, true, None).await;
    }

    /// `start`, with "Help hold keys" as `help` and what an earlier connection kept (`local`,
    /// the app's gk_local.bin).
    async fn start_with(
        &mut self,
        i: usize,
        platform: Platform,
        help: bool,
        local: Option<voipc_crypto::group_state::LocalGk>,
    ) {
        let settled = self
            .until(15_000, |w| {
                w.people[i].sync.seat_keys().is_some() && w.people[i].out.is_empty()
            })
            .await;
        assert!(settled, "seat keys settled");
        let mut floors = vec![];
        for (chan, conv) in self.chans.clone() {
            floors.push((chan, conv, self.floor(i, conv).await));
        }
        let seat_keys = self.people[i].sync.seat_keys();
        let now = self.now();
        let run = self.state.gk.run;
        let p = &mut self.people[i];
        let out = p.keying.start(GkStart {
            on: true,
            run,
            relay_clock: now / 1000,
            platform,
            help_hold_keys: help,
            user_id: p.sid,
            identity: p.signed.identity,
            account: Some(p.a),
            seat_keys,
            local,
            visible: true,
        });
        p.took(out, now);
        for (chan, conv, vault) in floors {
            self.track_with(i, chan, conv, vault);
        }
    }

    /// The vault's floor of `conv` for `i`, once in.
    async fn floor(&mut self, i: usize, conv: &str) -> VaultFloor {
        let mut vault = VaultFloor::Pending;
        for _ in 0..1_500 {
            vault = self.people[i].sync.gk_floor(conv);
            if !matches!(vault, VaultFloor::Pending) {
                break;
            }
            self.until(10, |_| false).await;
        }
        assert!(
            !matches!(vault, VaultFloor::Pending),
            "the vault's floors are in"
        );
        vault
    }

    /// `i` tracks text channel `chan` (log `conv`) later in its connection.
    async fn track(&mut self, i: usize, chan: ChannelId, conv: &str) {
        let vault = self.floor(i, conv).await;
        self.track_with(i, chan, conv, vault);
    }

    /// `i` tracks text channel `chan` (log `conv`) with the vault's floor and keeps its log.
    fn track_with(&mut self, i: usize, chan: ChannelId, conv: &str, vault: VaultFloor) {
        let now = self.now();
        let p = &mut self.people[i];
        let out = p.keying.track(
            GkTrack {
                channel_id: chan,
                group: conv.into(),
                kind: GroupKind::Text,
                anonymous: false,
                hide_members: false,
                viewer_admin: false,
                keeps_history: true,
            },
            vault,
        );
        p.took(out, now);
        let keep = p.sync.enter(conv);
        p.out.extend(keep);
        let sid = p.sid;
        self.state
            .gk
            .on_follow(chan, conv, GroupKind::Text, sid, Some(self.people[i].a));
        if !self.followers.contains(&sid) {
            self.followers.push(sid);
        }
    }

    /// `i`'s connection ends (what its group key sends at the end goes first) and a new one
    /// starts on the same account: a reconnect, or the app started again. It keeps what its
    /// `GroupKeying` kept (gk_local.bin: its floor, its keyholder pair), "Help hold keys" as
    /// `help`.
    async fn reconnect(&mut self, i: usize, platform: Platform, help: bool) {
        let now = self.now();
        let old = self.people[i].sid;
        let out = self.people[i].keying.end();
        self.people[i].took(out, now);
        let out: Vec<ClientMessage> = self.people[i].out.drain(..).collect();
        for m in out {
            self.send(old, m).await;
        }
        let local = self.people[i].keying.local().cloned();
        self.state.gk.on_session_end(old);
        self.followers.retain(|f| *f != old);
        let identity = self.people[i].signed.identity;
        let sid = self.session(&identity, self.people[i].a).await;
        let p = &mut self.people[i];
        p.sid = sid;
        p.st = SignalStores::new(&identity, sid);
        p.keying = GroupKeying::default();
        self.start_with(i, platform, help, local).await;
    }

    /// Settings → Privacy & data → "Help hold keys for text channels" switched in `i`.
    fn help(&mut self, i: usize, on: bool) {
        let now = self.now();
        let p = &mut self.people[i];
        let out = p.keying.set_volunteer(on);
        p.took(out, now);
    }

    /// One round: every queue drained into its app, what each sends handed over.
    async fn step(&mut self) {
        let now = self.now();
        let tick = now >= self.last_tick + 1_000;
        for i in 0..self.people.len() {
            let sid = self.people[i].sid;
            let frames = self.drain(sid).await;
            let p = &mut self.people[i];
            for f in &frames {
                p.frame(f, now);
            }
            if tick {
                p.tick(now);
            }
            let out: Vec<ClientMessage> = self.people[i].out.drain(..).collect();
            for m in out {
                if matches!(m, ClientMessage::KeyholdResign { .. }) {
                    self.people[i].resigns += 1;
                }
                if matches!(m, ClientMessage::KeyholdVolunteer { on: true, .. }) {
                    self.people[i].offers += 1;
                }
                if tracing_on() {
                    let what = format!("{m:?}");
                    eprintln!("    {sid} -> {}", &what[..what.len().min(100)]);
                }
                self.send(sid, m).await;
            }
        }
        if tick {
            self.last_tick = now;
        }
    }

    /// Runs until `done`, at most `ms`; whether it was.
    async fn until(&mut self, ms: u64, done: impl Fn(&World) -> bool) -> bool {
        let end = self.now() + ms;
        while self.now() < end {
            tokio::time::sleep(Duration::from_millis(10)).await;
            self.step().await;
            if done(self) {
                return true;
            }
        }
        done(self)
    }

    /// Whether `i` was told a set of exactly the accounts `who`.
    fn told(&self, i: usize, who: &[usize]) -> bool {
        let want: Vec<Option<MemberId>> = who
            .iter()
            .map(|&j| Some(MemberId::Account(self.people[j].a)))
            .collect();
        self.people[i]
            .told_holders()
            .is_some_and(|h| h.len() == want.len() && want.iter().all(|m| h.contains(m)))
    }
}

/// The app is the only desktop and the only keyholder; a browser account is seated beside it.
async fn app_and_browser() -> (World, usize, usize) {
    let mut w = World::new().await;
    let app = w.person("sola", Platform::Desktop).await;
    let keyed = w
        .until(20_000, |w| {
            w.people[app].epoch().is_some() && w.holders() == (1, 1)
        })
        .await;
    assert!(keyed, "the app started the group: {:?}", w.load());
    let web = w.person("webd", Platform::Browser).await;
    let seated = w
        .until(20_000, |w| {
            w.people[web].epoch().is_some() && w.told(web, &[app])
        })
        .await;
    assert!(
        seated,
        "the browser is seated, the app holds the keys: {:?}, told {:?}",
        w.load(),
        w.people[web].told_holders()
    );
    w.until(2_500, |_| false).await;
    assert_eq!(
        w.holders(),
        (1, 1),
        "no browser keyholder while the desktop volunteers (§5.6)"
    );
    (w, app, web)
}

/// The lane's g1e: the app switches "Help hold keys" off. The browser, the last resort now,
/// is promoted (the app, still in the set, signs it), then removes the app's entry; the
/// member list names the browser alone. A third account comes and posts: it is seated, its
/// post goes, and the others read it. The browser, promoted beside the app's entry, does not
/// resign for it (it resigns only for a desktop a header after its own promotion adds, §5.6).
#[tokio::test]
async fn e2e_g1e_help_off_on_the_only_desktop_keyholder_hands_the_keys_to_the_browser() {
    let (mut w, app, web) = app_and_browser().await;
    w.help(app, false);
    let handed = w
        .until(30_000, |w| {
            w.holders() == (1, 1) && w.told(web, &[web]) && w.told(app, &[web])
        })
        .await;
    assert!(
        handed,
        "the browser holds the keys, the app's entry is gone: {:?}, told web {:?}, app {:?}",
        w.load(),
        w.people[web].told_holders(),
        w.people[app].told_holders()
    );

    let newbie = w.person("newbie", Platform::Browser).await;
    let now = w.now();
    w.people[newbie].post(1, "hello from newbie", now);
    let read = w
        .until(30_000, |w| {
            w.people[newbie].epoch().is_some()
                && [app, web]
                    .iter()
                    .all(|&i| w.people[i].opened.iter().any(|t| t == "hello from newbie"))
        })
        .await;
    assert!(
        read,
        "the newcomer is seated and its post read: {:?}, newbie epoch {:?}, events {:?}",
        w.load(),
        w.people[newbie].epoch(),
        w.people[newbie].events
    );
    // Two browsers online: the newcomer is promoted beside the first, and nothing churns
    let settled = w.until(20_000, |w| w.holders() == (2, 2)).await;
    assert!(settled, "{:?}", w.load());
    w.until(5_000, |_| false).await;
    assert_eq!(w.holders(), (2, 2), "the set stays: {:?}", w.load());
    assert!(
        w.told(web, &[web, newbie]),
        "{:?}",
        w.people[web].told_holders()
    );
    assert_eq!(
        (w.people[web].resigns, w.people[newbie].resigns),
        (0, 0),
        "no browser resigned"
    );
}

/// Switched on again after the hand-over: the app outranks the browser, so it is promoted
/// (the hand-over), the browser resigns for the desktop that header added, and the app holds
/// the keys alone again.
#[tokio::test]
async fn e2e_g1e_help_on_again_after_the_hand_over_takes_the_keys_back_to_the_app() {
    let (mut w, app, web) = app_and_browser().await;
    w.help(app, false);
    let handed = w
        .until(30_000, |w| w.holders() == (1, 1) && w.told(web, &[web]))
        .await;
    assert!(handed, "{:?}", w.load());
    w.help(app, true);
    let back = w
        .until(30_000, |w| {
            w.holders() == (1, 1) && w.told(web, &[app]) && w.told(app, &[app])
        })
        .await;
    assert!(
        back,
        "the app holds the keys alone again: {:?}, told web {:?}",
        w.load(),
        w.people[web].told_holders()
    );
    assert_eq!(w.people[web].resigns, 1, "the browser gave way once");
    let now = w.now();
    w.people[web].post(2, "after the switch went on", now);
    let read = w
        .until(15_000, |w| {
            w.people[app]
                .opened
                .iter()
                .any(|t| t == "after the switch went on")
        })
        .await;
    assert!(read, "{:?}", w.load());
}

/// The control: one of two desktop keyholders switches off. The other, online, removes its
/// entry at once; the browser is not promoted (an account desktop volunteers), and a newcomer
/// is seated and read. Switched on again, the first is promoted beside the second (fewer than
/// two online).
#[tokio::test]
async fn e2e_g1e_control_help_off_on_one_of_two_desktop_keyholders_removes_its_entry() {
    let (mut w, app, web) = app_and_browser().await;
    let two = w.person("solb", Platform::Desktop).await;
    let both = w
        .until(30_000, |w| {
            w.holders() == (2, 2) && w.told(web, &[app, two])
        })
        .await;
    assert!(both, "the second desktop is promoted: {:?}", w.load());
    w.help(app, false);
    let removed = w
        .until(30_000, |w| w.holders() == (1, 1) && w.told(web, &[two]))
        .await;
    assert!(
        removed,
        "the other desktop removed the app's entry: {:?}, told {:?}",
        w.load(),
        w.people[web].told_holders()
    );
    w.until(3_000, |_| false).await;
    assert_eq!(w.holders(), (1, 1), "no browser beside an online desktop");
    let newbie = w.person("newbie", Platform::Browser).await;
    let now = w.now();
    w.people[newbie].post(3, "hello under solb", now);
    let read = w
        .until(30_000, |w| {
            w.people[newbie].epoch().is_some()
                && [app, web, two]
                    .iter()
                    .all(|&i| w.people[i].opened.iter().any(|t| t == "hello under solb"))
        })
        .await;
    assert!(read, "{:?}", w.load());
    w.help(app, true);
    let again = w
        .until(30_000, |w| {
            w.holders() == (2, 2) && w.told(web, &[app, two])
        })
        .await;
    assert!(again, "the app is promoted again: {:?}", w.load());
}

/// fix-w2's "still open" (follow-up item 4): the app switches "Help hold keys" off while no
/// other volunteer is online, so it stays on duty as no volunteer. Then it reconnects (or the
/// app starts again) with the switch still off. It offered nothing at its start, so its entry
/// was offline for good: a browser that came later was never promoted (nothing online could
/// sign it), a newcomer's post waited, and the channel waited the hour of a Regenesis. Its new
/// connection now hands its entry over (on, resign, off: no wire change): back on duty, it
/// signs the browser's promotion, the browser removes its entry, and a newcomer is read.
#[tokio::test]
async fn e2e_g1e_help_off_on_the_only_keyholder_hands_over_after_a_reconnect_with_it_off() {
    let mut w = World::new().await;
    let app = w.person("sola", Platform::Desktop).await;
    let keyed = w
        .until(20_000, |w| {
            w.people[app].epoch().is_some() && w.holders() == (1, 1)
        })
        .await;
    assert!(keyed, "the app started the group: {:?}", w.load());
    w.help(app, false);
    w.until(3_000, |_| false).await;
    assert_eq!(
        w.holders(),
        (1, 1),
        "no other volunteer: on duty as no volunteer (fix w2)"
    );
    w.reconnect(app, Platform::Desktop, false).await;
    let back = w.until(15_000, |w| w.holders() == (1, 1)).await;
    assert!(
        back,
        "the app's entry is online for its dues after the reconnect with the switch off: {:?}",
        w.load()
    );
    let web = w.person("webd", Platform::Browser).await;
    let handed = w
        .until(30_000, |w| {
            w.holders() == (1, 1) && w.told(web, &[web]) && w.told(app, &[web])
        })
        .await;
    assert!(
        handed,
        "the browser holds the keys, the app's entry is gone: {:?}, told web {:?}, app {:?}",
        w.load(),
        w.people[web].told_holders(),
        w.people[app].told_holders()
    );
    let newbie = w.person("newbie", Platform::Browser).await;
    let now = w.now();
    w.people[newbie].post(4, "hello after the reconnect", now);
    let read = w
        .until(30_000, |w| {
            w.people[newbie].epoch().is_some()
                && [app, web].iter().all(|&i| {
                    w.people[i]
                        .opened
                        .iter()
                        .any(|t| t == "hello after the reconnect")
                })
        })
        .await;
    assert!(read, "the newcomer is seated and read: {:?}", w.load());
    w.until(5_000, |_| false).await;
    assert_eq!(
        w.holders(),
        (2, 2),
        "the newcomer beside the browser, the app never again: {:?}",
        w.load()
    );
}

/// Follow-up item 4 (review H4): the app holds two text channels and comes back with "Help
/// hold keys" off; it meets the second channel's set only after its first hand-over (tracked
/// later). The second hand-over's offer lets the first one's resign go at the relay (an offer
/// again, `volunteer`), so it resigns every held entry again, the first channel's too: both
/// entries stay on duty as no volunteer. And no hand-over goes after it (review H1).
#[tokio::test]
async fn e2e_g1e_a_second_hand_over_resigns_every_held_entry_and_both_stay_on_duty() {
    let mut w = World::new().await;
    w.chans = vec![(CHAN, CONV), (CHAN2, CONV2)];
    let app = w.person("sola", Platform::Desktop).await;
    let keyed = w
        .until(30_000, |w| {
            w.holders_in(CHAN) == (1, 1) && w.holders_in(CHAN2) == (1, 1)
        })
        .await;
    assert!(
        keyed,
        "the app started both groups: {:?} {:?}",
        w.load_in(CHAN),
        w.load_in(CHAN2)
    );
    w.help(app, false);
    w.until(3_000, |_| false).await;
    assert_eq!(
        (w.holders_in(CHAN), w.holders_in(CHAN2)),
        ((1, 1), (1, 1)),
        "no other volunteer: on duty as no volunteer in both (fix w2)"
    );
    // The app starts again with the switch off; the second channel is met only later
    w.chans = vec![(CHAN, CONV)];
    w.reconnect(app, Platform::Desktop, false).await;
    let first = w.until(15_000, |w| w.online(CONV) == 1).await;
    assert!(first, "the first hand-over: {:?}", w.load_in(CHAN));
    w.until(3_000, |_| false).await;
    assert_eq!(
        (w.online(CONV), w.online(CONV2)),
        (1, 0),
        "harness: the second channel's entry is offline until it is met"
    );
    let offers = w.people[app].offers;
    w.track(app, CHAN2, CONV2).await;
    let second = w.until(15_000, |w| w.online(CONV2) == 1).await;
    assert!(second, "the second hand-over: {:?}", w.load_in(CHAN2));
    w.until(5_000, |_| false).await;
    assert_eq!(
        (w.online(CONV), w.online(CONV2)),
        (1, 1),
        "both entries on duty after the second hand-over"
    );
    assert_eq!(
        (w.holders_in(CHAN).0, w.holders_in(CHAN2).0),
        (1, 1),
        "the app's entries stay the sets"
    );
    assert_eq!(
        w.people[app].offers - offers,
        1,
        "one hand-over for the second channel, none after it"
    );
}
