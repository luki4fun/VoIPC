//! Media on this connection that we cannot open (no key for its epoch or its sender, or a key
//! that does not fit): from whom and since when, told to the page once it has lasted, and the
//! room's keys asked again while it does. The browser's `key-health.ts`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tracing::{info, warn};

use super::camera_view::CameraView;
use super::emit_server;
use crate::gk_net::GkLink;

/// Media from someone that does not open for this long is told: longer than a join's seat or
/// a switch of epochs takes to arrive (a room's join batch is 250 ms, a switch 300 ms).
pub(crate) const UNREADABLE_AFTER: Duration = Duration::from_secs(3);
/// While it lasts the room's keys are asked again this often (the fetch has its own pace).
pub(crate) const ASK_EVERY: Duration = Duration::from_secs(5);
/// Someone whose media that did not open stopped coming (they left, went silent, turned
/// their camera off) is unreadable no more after this long.
pub(crate) const QUIET_AFTER: Duration = Duration::from_secs(4);

/// One sender whose media does not open.
struct Sender {
    since: Instant,
    last: Instant,
    told: bool,
}

/// What a report changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Moved {
    /// Who is told unreadable changed: the page hears the whole list.
    pub(crate) told: bool,
    /// The room's keys are due another ask.
    pub(crate) ask: bool,
}

/// Whose media does not open, by the clock handed in. No IO: `KeyHealth` carries it out.
#[derive(Default)]
pub(crate) struct Unreadable {
    senders: HashMap<u32, Sender>,
    asked: Option<Instant>,
}

impl Unreadable {
    /// A packet of `user`'s did not open.
    pub(crate) fn failed(&mut self, user: u32, now: Instant) -> Moved {
        let s = self.senders.entry(user).or_insert(Sender {
            since: now,
            last: now,
            told: false,
        });
        s.last = now;
        let lasted = now.duration_since(s.since) >= UNREADABLE_AFTER;
        let told = lasted && !std::mem::replace(&mut s.told, true);
        let ask = lasted
            && self
                .asked
                .is_none_or(|at| now.duration_since(at) >= ASK_EVERY);
        if ask {
            self.asked = Some(now);
        }
        Moved { told, ask }
    }

    /// A packet of `user`'s opened: whether they were told unreadable.
    pub(crate) fn opened(&mut self, user: u32) -> bool {
        self.senders.remove(&user).is_some_and(|s| s.told)
    }

    /// Those whose media that did not open stopped coming: whether anyone told goes.
    pub(crate) fn sweep(&mut self, now: Instant) -> bool {
        let mut told = false;
        self.senders.retain(|_, s| {
            let quiet = now.duration_since(s.last) >= QUIET_AFTER;
            told |= quiet && s.told;
            !quiet
        });
        told
    }

    /// Another room, or none: whether anyone was told.
    pub(crate) fn forget(&mut self) -> bool {
        self.asked = None;
        let told = self.senders.values().any(|s| s.told);
        self.senders.clear();
        told
    }

    /// Whether `user` is told unreadable: nothing is asked of a sender whose media does not
    /// open (a keyframe, a loss report), since no answer of theirs would.
    pub(crate) fn is_told(&self, user: u32) -> bool {
        self.senders.get(&user).is_some_and(|s| s.told)
    }

    /// Those told, lowest id first.
    pub(crate) fn told(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self
            .senders
            .iter()
            .filter(|(_, s)| s.told)
            .map(|(u, _)| *u)
            .collect();
        ids.sort_unstable();
        ids
    }

    fn is_empty(&self) -> bool {
        self.senders.is_empty()
    }
}

/// Who is told unreadable now, to whoever shows or acts on it.
type Tell = Box<dyn Fn(&[u32]) + Send + Sync>;
/// The room's keys asked again.
type Ask = Box<dyn Fn() + Send + Sync>;

/// One connection's: the receive tasks report to it, it tells the page (`media-unreadable`,
/// the whole list each time) and the camera tiles, and asks the room's keys
/// (`gk_net::voice_unreadable`).
pub(crate) struct KeyHealth {
    state: Mutex<Unreadable>,
    /// Anyone in `state`: the receive tasks' fast path reads this, not the lock.
    any: AtomicBool,
    server: Arc<str>,
    /// Who is told unreadable now, to whoever shows or acts on it.
    tell: Tell,
    /// The room's keys asked again.
    ask: Ask,
}

impl KeyHealth {
    /// The connection's: the page hears the list, a camera tile whose frames do not open asks
    /// its sender nothing, and the ask goes to the group key on a task of its own.
    pub(crate) fn of(link: GkLink, cameras: Arc<CameraView>) -> KeyHealth {
        let (app, server) = (link.app.clone(), link.server.clone());
        let tell = move |users: &[u32]| {
            cameras.sealed(users);
            emit_server(
                &app,
                &server,
                "media-unreadable",
                serde_json::json!({ "users": users }),
            );
        };
        let server = link.server.clone();
        let ask = move || {
            let link = link.clone();
            tokio::spawn(async move { crate::gk_net::voice_unreadable(&link).await });
        };
        KeyHealth::new(server, Box::new(tell), Box::new(ask))
    }

    pub(crate) fn new(server: Arc<str>, tell: Tell, ask: Ask) -> KeyHealth {
        KeyHealth {
            state: Mutex::new(Unreadable::default()),
            any: AtomicBool::new(false),
            server,
            tell,
            ask,
        }
    }

    /// One that tells and asks nobody: for a receive task run with no connection around it.
    #[cfg(test)]
    pub(crate) fn quiet() -> Arc<KeyHealth> {
        Arc::new(KeyHealth::new(
            Arc::from("test"),
            Box::new(|_| {}),
            Box::new(|| {}),
        ))
    }

    /// A packet of `user`'s did not open (`why`, for the log: no key, or a key that failed).
    pub(crate) fn failed(&self, user: u32, why: &'static str) {
        self.failed_at(user, why, Instant::now());
    }

    /// [`Self::failed`] by the clock handed in.
    pub(crate) fn failed_at(&self, user: u32, why: &'static str, now: Instant) {
        let (moved, told) = {
            let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let moved = s.failed(user, now);
            (moved, s.told())
        };
        self.any.store(true, Ordering::Relaxed);
        if moved.told {
            warn!(server = %self.server, user, why, "media from them does not open: the room's keys are asked again");
            (self.tell)(&told);
        }
        if moved.ask {
            (self.ask)();
        }
    }

    /// A packet of `user`'s opened.
    pub(crate) fn opened(&self, user: u32) {
        if !self.any.load(Ordering::Relaxed) {
            return;
        }
        let (was, told) = {
            let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let was = s.opened(user);
            self.any.store(!s.is_empty(), Ordering::Relaxed);
            (was, s.told())
        };
        if was {
            info!(server = %self.server, user, "media from them opens again");
            (self.tell)(&told);
        }
    }

    /// Each tick of a receive task: those gone quiet are let go.
    pub(crate) fn sweep(&self) {
        if !self.any.load(Ordering::Relaxed) {
            return;
        }
        let (was, told) = {
            let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let was = s.sweep(Instant::now());
            self.any.store(!s.is_empty(), Ordering::Relaxed);
            (was, s.told())
        };
        if was {
            (self.tell)(&told);
        }
    }

    /// Another room, or none.
    pub(crate) fn forget(&self) {
        let was = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .forget();
        self.any.store(false, Ordering::Relaxed);
        if was {
            (self.tell)(&[]);
        }
    }

    /// Whether `user`'s media is told unreadable.
    pub(crate) fn is_told(&self, user: u32) -> bool {
        self.any.load(Ordering::Relaxed)
            && self
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_told(user)
    }
}

#[cfg(test)]
mod tests;
