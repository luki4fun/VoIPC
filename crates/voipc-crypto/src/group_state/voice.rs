//! Voice keys from the room's epoch key (plan part 5, spec §5.9, §3.10). A voice room is a
//! group of its own, and nobody mints or sends a media key: each time the room's head epoch
//! key is new, the host gets the epochs held (`GkOut::voice`), and the `MediaKeyRing` in
//! group-key mode derives every sender's key from `CK_e` and that sender's seat: ours from our
//! own pair, each other one's from the room's roster (`VoiceSeats`). Ours goes under the name
//! the roster gives our pair, as every receiver derives it, once the roster names us.
//!
//! Voice never stops: an exit no opening covered within 46 s is told (`leaver_may_hear`), and
//! a gated room's names fold as its Joins come, whether this member writes or not, a failed
//! fold telling why while voice goes on (chat in the room still holds, as a text writer's
//! does).

use std::collections::HashMap;

use super::member::Member;
use super::{names, writer, GkCtx, GkEvent, GkOut, VoiceKeys, Warn, Who};
use crate::group_key::{GroupKind, MemberId};

/// A sender moves to a new epoch this long after taking it, so a receiver a little slower to
/// take it loses no packet (open choice 8).
pub(super) const SWITCH_MS: u64 = 300;

/// This connection's voice rooms, by channel.
#[derive(Default)]
pub(super) struct Voice {
    rooms: HashMap<u32, Room>,
}

#[derive(Default)]
struct Room {
    /// The generation, newest epoch and switch time last handed out.
    sent: Option<([u8; 16], u32, u64)>,
    /// `leaver_may_hear` was told for the exits holding now.
    warned: bool,
    /// The roster moved while no key was held (a refused post clears them): the keys go
    /// again once one is, though their epoch went out before.
    owed: bool,
}

impl Voice {
    /// After a frame or a tick (`moved`: a header was taken). The keys go out whenever the
    /// head epoch's key is one not handed out yet, not only with a header: a refetch can
    /// bring the key of a head already taken. A new epoch is sent under `SWITCH_MS` after,
    /// the first keys and a new generation's at once.
    pub(super) fn after_take(
        &mut self,
        who: &Who,
        m: &mut Member,
        moved: bool,
        c: &mut GkCtx,
        out: &mut GkOut,
    ) {
        let fresh = std::mem::take(&mut m.names.fresh);
        if m.t.kind != GroupKind::Voice {
            return;
        }
        let room = self.rooms.entry(m.t.channel_id).or_default();
        let late = m
            .floor
            .as_ref()
            .is_some_and(|f| m.writer.exit_holds(&f.gen, c.now));
        if late && !room.warned {
            out.events.push(GkEvent::Warning {
                channel_id: m.t.channel_id,
                kind: Warn::LeaverMayHear,
                n: 0,
            });
        }
        room.warned = late;
        if (moved || fresh) && m.head.as_ref().is_some_and(|h| h.header().gated) {
            names::fold(m, who, c, out);
        }
        let Some(k) = m.current_key() else {
            return;
        };
        let (gen, epoch) = (k.gen, k.epoch);
        let same = room.sent.filter(|(g, e, _)| (*g, *e) == (gen, epoch));
        if same.is_some() && !room.owed {
            return;
        }
        let new_generation = room.sent.is_none_or(|(g, _, _)| g != gen);
        let switch_at = match same {
            Some((_, _, at)) => at,
            None if new_generation => c.now,
            None => c.now.saturating_add(SWITCH_MS),
        };
        if let Some(v) = keys(who, m, switch_at, new_generation) {
            room.sent = Some((gen, epoch, switch_at));
            room.owed = false;
            out.voice.push(v);
        }
    }

    /// The room's roster moved (`m.voice_seats`): once keys went out, they go again with it,
    /// at the switch time they had; while none is held, once one is.
    pub(super) fn seats_in(&mut self, who: &Who, m: &Member, out: &mut GkOut) {
        let Some(room) = self.rooms.get_mut(&m.t.channel_id) else {
            return;
        };
        let Some((_, _, switch_at)) = room.sent else {
            return;
        };
        match keys(who, m, switch_at, false) {
            Some(v) => out.voice.push(v),
            None => room.owed = true,
        }
    }

    /// Out of the room: what was handed out goes with it, so a return hands it out again.
    pub(super) fn untrack(&mut self, channel_id: u32) {
        self.rooms.remove(&channel_id);
    }
}

/// The room's keys as the ring takes them: the epochs held of the newest key's generation
/// (at most two), our own seat and the roster.
fn keys(who: &Who, m: &Member, switch_at: u64, new_generation: bool) -> Option<VoiceKeys> {
    let gen = m.keys.last()?.gen;
    let mut epochs: Vec<_> = m
        .keys
        .iter()
        .filter(|k| k.gen == gen)
        .map(|k| (k.epoch, k.d_e, k.ck.clone()))
        .collect();
    epochs.sort_by_key(|(e, _, _)| *e);
    let tag = who.conn.pair()?.public().tag_dh();
    Some(VoiceKeys {
        channel_id: m.t.channel_id,
        group: m.t.group.clone(),
        gen,
        epochs,
        own: (own_m(who, m, tag), tag),
        seats: m
            .voice_seats
            .iter()
            .map(|(u, s)| (*u, MemberId::from(s.m), s.sx))
            .collect(),
        switch_at,
        new_generation,
    })
}

/// Our seat's name: the connection's pair is named by the account, or by the connection for a
/// guest and in an anonymous room that is not gated (open choice 11). The relay names it when
/// it seats it and the room's flags may change since, so ours is the name the roster gives our
/// pair, which every receiver derives our key under; one of our own two only, so no roster
/// moves it elsewhere. Before the roster names us, the name our posts go under (`writer_m`).
fn own_m(who: &Who, m: &Member, tag: [u8; 8]) -> MemberId {
    let ours = |n: &MemberId| match n {
        MemberId::Conn(u) => *u == who.user_id,
        MemberId::Account(a) => who.account == Some(*a),
    };
    m.voice_seats
        .get(&who.user_id)
        .filter(|s| s.sx == tag)
        .map(|s| MemberId::from(s.m))
        .filter(ours)
        .unwrap_or_else(|| writer::writer_m(m, who))
}

#[cfg(test)]
mod tests;
