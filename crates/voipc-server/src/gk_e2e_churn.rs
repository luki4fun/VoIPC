//! People come to a voice room, go, are kicked, lose their connection and come back, in an
//! order and at moments a seed picks: once each sequence settles, everybody in the room is
//! seated and nobody else, they are all on one epoch, and each hears each other. The relay's
//! real session path and the members' real apps (`gk_e2e_v2.rs`), on a paused clock.
//!
//! `GK_CHURN_SEED=<n>` runs that seed alone and says what happened in it, `<from>..<to>` those.

use std::fmt::Write;
use std::sync::Arc;
use std::time::Duration;

use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use voipc_crypto::generate_identity_key_pair;
use voipc_crypto::group_state::Platform;
use voipc_protocol::messages::{ClientMessage, ServerMessage};
use voipc_protocol::types::ChannelId;
use voipc_relay_rate::RateLimiter;

use crate::gk_e2e_r2::Conn;
use crate::gk_e2e_tests::tracing_on;
use crate::gk_e2e_v2::{pair_mut, room_state, Device, ROOM};
use crate::state::ServerState;

const SEEDS: u64 = 200;
const MOVES: usize = 9;

/// The longest an app takes to look at what came, a round trip and a commit's build: each
/// person has one of these.
const LAGS_MS: [u64; 4] = [30, 120, 400, 800];

/// How long a room may take to settle after its last move, by the relay's clock: an exit
/// batch, a Remove, a Promote and a Join each a round trip after the other, with the gap
/// between two openings. Less than any wait after a missed deadline adds to it.
const QUIET_MS: u64 = 15_000;

/// One person at one app, connected all along but for a moment (`Room::reconnect`).
struct Person {
    app: Device,
    /// Whether the app stands in the room, as the relay last told it.
    inside: bool,
    /// When it looks at what came next, and the longest it takes to.
    looks: u64,
    lag: u64,
}

struct Room {
    state: Arc<ServerState>,
    rng: StdRng,
    people: Vec<Person>,
    /// Signed in with the admin token, never in the room.
    admin: Conn,
    began: u64,
    said: String,
}

impl Room {
    async fn new(seed: u64) -> Room {
        let state = room_state(true, false);
        let mut admin = Conn::open(&state, "admin", &generate_identity_key_pair()).await;
        admin
            .send(&ClientMessage::AdminLogin {
                token: "test-admin-token".into(),
            })
            .await;
        let mut room = Room {
            began: state.gk.now(),
            state,
            rng: StdRng::seed_from_u64(seed),
            people: vec![],
            admin,
            said: String::new(),
        };
        for _ in 0..room.rng.random_range(3..=4) {
            let p = room.person().await;
            room.people.push(p);
        }
        room
    }

    async fn person(&mut self) -> Person {
        let app = Device::open(&self.state, None, Platform::Desktop, true, false).await;
        // The join budget runs by the real clock, which hardly moves here
        self.state.sessions.get_mut(&app.sid).unwrap().join_rate = RateLimiter::new(1e6, 1e6);
        Person {
            app,
            inside: false,
            looks: 0,
            lag: LAGS_MS[self.rng.random_range(0..LAGS_MS.len())],
        }
    }

    fn say(&mut self, what: std::fmt::Arguments) {
        let at = self.state.gk.now() - self.began;
        let _ = write!(self.said, " {at}:{what}");
    }

    /// Whether the relay has person `i` in the room.
    fn stands(&self, i: usize) -> bool {
        self.state
            .sessions
            .get(&self.people[i].app.sid)
            .is_some_and(|s| s.channel_id == ROOM)
    }

    /// Runs every app until `end`, each looking at what came at moments of its own.
    async fn run(&mut self, end: u64) {
        loop {
            let now = self.state.gk.now();
            if now >= end {
                return;
            }
            for i in 0..self.people.len() {
                if self.people[i].looks <= now {
                    self.look(i).await;
                    let lag = self.rng.random_range(5..=self.people[i].lag);
                    self.people[i].looks = self.state.gk.now() + lag;
                }
            }
            let next = self.people.iter().map(|p| p.looks).min().unwrap().min(end);
            let wait = next.saturating_sub(self.state.gk.now());
            tokio::time::sleep(Duration::from_millis(wait)).await;
        }
    }

    /// Person `i`'s app takes what the relay sent. As the hosts do, it follows the room's
    /// group while the relay has it in the room.
    async fn look(&mut self, i: usize) {
        let p = &mut self.people[i];
        let mut send = vec![];
        for f in p.app.conn.drain().await {
            let now = self.state.gk.now();
            let at = match &f {
                ServerMessage::UserList { channel_id, .. } => Some(*channel_id == ROOM),
                ServerMessage::Kicked { .. } => Some(false),
                _ => None,
            };
            send.extend(p.app.frame(f, now));
            match at {
                Some(true) if !p.inside => send.extend(p.app.track(now)),
                Some(false) if p.inside => {
                    p.app.ring.clear();
                    send.extend(p.app.untrack(now))
                }
                _ => {}
            }
            p.inside = at.unwrap_or(p.inside);
        }
        send.extend(p.app.tick(self.state.gk.now()));
        p.app.send_all(send).await;
    }

    async fn go(&mut self, i: usize, channel_id: ChannelId) {
        let m = ClientMessage::JoinChannel {
            channel_id,
            password: None,
        };
        self.people[i].app.conn.send(&m).await;
    }

    /// Something person `i` can do from where it stands, or that is done to it.
    async fn turn(&mut self, i: usize) {
        if !self.stands(i) {
            self.say(format_args!("{i} joins"));
            return self.go(i, ROOM).await;
        }
        match self.rng.random_range(0..10) {
            0..5 => {
                self.say(format_args!("{i} leaves"));
                self.go(i, 0).await
            }
            5..7 => {
                self.say(format_args!("{i} joins again"));
                self.go(i, ROOM).await
            }
            7..9 => {
                self.say(format_args!("{i} is kicked"));
                let kick = ClientMessage::KickUser {
                    channel_id: ROOM,
                    user_id: self.people[i].app.sid,
                };
                self.admin.send(&kick).await
            }
            _ => {
                self.say(format_args!("{i} reconnects"));
                self.people[i] = self.person().await;
            }
        }
    }

    /// The time to the next move: within a round trip, within a batch, or past one.
    fn gap(&mut self) -> u64 {
        match self.rng.random_range(0..3) {
            0 => self.rng.random_range(1..=80),
            1 => self.rng.random_range(80..=700),
            _ => self.rng.random_range(700..=3_500),
        }
    }

    /// What is not as it should be with the room at rest.
    fn wrong(&mut self) -> Option<String> {
        let who: Vec<usize> = (0..self.people.len()).filter(|i| self.stands(*i)).collect();
        let load = self.state.gk.stats();
        let Some(g) = load.iter().find(|g| g.channel_id == ROOM) else {
            return Some("the room has no group".into());
        };
        if g.missed_deadlines > 0 {
            return Some("a keyholder that answered in time was told it missed".into());
        }
        if (g.seats as usize, g.joins_waiting, g.exits_waiting) != (who.len(), 0, 0) {
            return Some(format!(
                "{who:?} in the room, {} seated, {} waiting for a seat, {} to be put out",
                g.seats, g.joins_waiting, g.exits_waiting
            ));
        }
        let epochs: Vec<_> = who.iter().map(|i| self.people[*i].app.epoch()).collect();
        if epochs.iter().any(|e| e.is_none() || *e != epochs[0]) {
            let of: Vec<_> = epochs.iter().map(|e| e.map(|e| e.1)).collect();
            return Some(format!("{who:?} are on epochs {of:?}"));
        }
        let epoch = epochs.first()?.map_or(0, |e| e.1);
        for &a in &who {
            for &b in who.iter().filter(|b| **b != a) {
                let (from, to) = pair_mut(&mut self.people, a, b);
                // Not under the key it sends with (`hears`): from when it takes a new epoch's is
                // told by the real clock
                let (sid, stream) = (from.app.sid, from.app.ring.stream_id());
                let key = |p: &mut Person| {
                    let k = p.app.ring.get_for(ROOM, sid, stream, epoch as u16);
                    k.map(|k| k.to_bytes())
                };
                let sent = key(from);
                if sent.is_none() || key(to) != sent {
                    return Some(format!("{b} does not hear {a}"));
                }
            }
        }
        None
    }

    /// One sequence; what is wrong once it had time to settle.
    async fn play(&mut self) -> Option<String> {
        let mut i = 0;
        for _ in 0..MOVES {
            // The same person more often than not: it is who comes back that gets lost
            if self.rng.random_bool(0.4) {
                i = self.rng.random_range(0..self.people.len());
            }
            self.turn(i).await;
            let end = self.state.gk.now() + self.gap();
            self.run(end).await;
        }
        // An empty room says nothing
        for i in 0..2 {
            if !self.stands(i) {
                self.turn(i).await;
            }
        }
        let end = self.state.gk.now() + QUIET_MS;
        let mut wrong = Some(String::new());
        while wrong.is_some() && self.state.gk.now() < end {
            let next = self.state.gk.now() + 250;
            self.run(next).await;
            wrong = self.wrong();
        }
        self.say(format_args!("at rest"));
        match wrong {
            None => self.unanswered().await,
            wrong => wrong,
        }
    }

    /// Everybody in the room asks for its head, as an app does that hears nothing: who is told
    /// to wait instead waits for a seat it holds, and for good.
    async fn unanswered(&mut self) -> Option<String> {
        for i in (0..self.people.len())
            .filter(|i| self.stands(*i))
            .collect::<Vec<_>>()
        {
            let p = &mut self.people[i].app;
            p.conn.drain().await;
            let ask = ClientMessage::EpochFetch {
                group: p.group.clone(),
                have: None,
                at: vec![],
                seat: None,
            };
            p.conn.send(&ask).await;
            let got = p.conn.drain().await;
            if !got
                .iter()
                .any(|m| matches!(m, ServerMessage::EpochIn { .. }))
            {
                return Some(format!("{i} asks for the head and gets {got:?}"));
            }
        }
        None
    }
}

/// Seed `seed` from the start on a clock of its own: what is wrong, and what led there.
fn run(seed: u64) -> (Option<String>, String) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(async {
            let _ = tracing_on();
            let mut room = Room::new(seed).await;
            let wrong = room.play().await;
            (wrong, room.said)
        })
}

#[test]
fn after_any_comings_and_goings_a_voice_room_seats_who_is_in_it_and_they_all_hear_each_other() {
    let asked = std::env::var("GK_CHURN_SEED").ok();
    let seeds: Vec<u64> = match &asked {
        None => (0..SEEDS).collect(),
        Some(s) => match s.split_once("..") {
            Some((a, b)) => (a.parse().unwrap()..b.parse().unwrap()).collect(),
            None => vec![s.parse().unwrap()],
        },
    };
    let one = seeds.len() == 1;
    // Half the machine: other tests beside this one keep to real deadlines
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2));
    let share = seeds.len().div_ceil(threads);
    let bad: Vec<String> = std::thread::scope(|s| {
        let runs: Vec<_> = seeds
            .chunks(share)
            .map(|seeds| {
                s.spawn(|| {
                    let ran = seeds.iter().map(|seed| (*seed, run(*seed)));
                    ran.filter_map(|(seed, (wrong, said))| {
                        if one {
                            println!("seed {seed}:{said}");
                        }
                        Some(format!("seed {seed}: {}\n   {said}", wrong?))
                    })
                    .collect::<Vec<_>>()
                })
            })
            .collect();
        runs.into_iter().flat_map(|r| r.join().unwrap()).collect()
    });
    assert!(
        bad.is_empty(),
        "{} of {} sequences did not settle:\n{}",
        bad.len(),
        seeds.len(),
        bad.join("\n")
    );
}
