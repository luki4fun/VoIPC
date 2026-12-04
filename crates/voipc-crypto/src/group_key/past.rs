//! Past epochs, for kept history (plan open choice 22, part 4): a member
//! that reads a kept post from an epoch it never took takes that epoch's
//! key for reading only. Its floor never moves for it, and no header taken
//! here is ever a head.
//!
//! The header taken is the one whose bucket root holds the member's leaf
//! then (§5.10: "a reader opens it from its seat at epoch `e`"): the epoch's
//! opening header, or for a seat a Join added after it, one of the epoch's
//! Join headers together with the opening. Such a Join is that epoch's: it
//! names the opening as its `epoch_parent` in its own epoch and generation,
//! stands on the opening's keyholder set (`kh_parent`), keeps its gate and
//! seeds, and is signed by a keyholder of that set. Its `confirm` and the
//! opening's both hold for the key the seal gives.
//!
//! A past header is taken in one of two ways:
//! - **anchored**: the device holds a keyholder header of the same
//!   generation (its floor's `kh`) at or after the past epoch's own, and the
//!   keyholder headers the relay sent lead back from it by `kh_parent`
//!   digests to the past epoch's own. Each link is the very header its
//!   successor names, so the past epoch's set is the one the device's own
//!   chain stands on, and the past header is signed by that set (or is a
//!   link itself);
//! - **on the binding alone**, with no such anchor (a fresh device, a
//!   browser, an older generation, or an anchor older than the past epoch,
//!   which no backward walk reaches): the seal opens under the device's own
//!   `BK` for its leaf and `confirm` passes. The seal names `D_e`, so only a
//!   holder of that `BK` made it for this very opening, and `confirm` binds
//!   the `CK` it gives to the header's epoch. A Join taken this way is
//!   checked against the set the opening names: the opening's own, or the
//!   header whose digest is the opening's `kh_parent`, which the relay sends
//!   among the keyholder headers.
//!
//! "Own" is the whole of the binding (§5.10, `PastBk`): a `BK` from a row
//! under the `s_m` of the account's self-row (or an `RB` of its history
//! row), which only the account's devices open, or from a welcome whose
//! `s_m` is that self-row's. A welcome binds no more than its sender's `KX`,
//! and with no anchor the relay names the sender: it can make a keyholder
//! pair of its own, seat the account's published seat keys under a `BK` it
//! chose, and build every header around a `CK` it chose. Such a `BK`
//! (`PastBk::Relayed`) counts only where the walk from an anchor reaches the
//! header, whose signed `confirm` then names the epoch's real `CK`.
//!
//! Either way the leaf sits in the header's bucket root and the seal and
//! `confirm` pass: a past epoch's `CK` is never taken on a header alone.

use zeroize::Zeroizing;

use super::ctx::{Epoch, Group, GroupKind, Version};
use super::derive::{confirm_ok, open_seal};
use super::header::SignedHeader;
use super::merkle::{path_ok, Leaf, Path};
use super::rules::{check_signer, Refusal};
use super::MAX_WALK;

/// What the relay sends for one past epoch (`EpochIn` with `past` set),
/// each header past rule 1 (`check_form`).
pub struct PastIn<'a> {
    /// The header whose bucket root holds the member's leaf: the past
    /// epoch's opening header, or one of its Join headers (`take_past_at`).
    pub header: &'a SignedHeader,
    /// Keyholder headers back from the anchor, newest first, each the one
    /// the header before it names by `kh_parent`. With no anchor, for a Join
    /// whose opening sets no keyholders: the header the opening names.
    pub khs: &'a [SignedHeader],
    /// The member's leaf then, with its path.
    pub leaf: &'a Leaf,
    pub path: &'a Path,
    /// The seal of that epoch's `CK` to the leaf's version.
    pub seal: &'a [u8],
}

/// The device's bucket key for the leaf's version, by how it came.
#[derive(Clone, Copy)]
pub enum PastBk<'a> {
    /// The device's own (§5.10): from a row under the `s_m` of its account's
    /// self-row, or an `RB` of its history row, or from a welcome whose `s_m`
    /// is that self-row's. Taken on the binding alone too.
    Own(&'a [u8; 32]),
    /// On a sender the relay named alone (a seat welcome, or a seed
    /// welcome's `s_m`), or held this run: the relay may have chosen it.
    /// Taken only where the walk from an anchor reaches the header.
    Relayed(&'a [u8; 32]),
}

impl PastBk<'_> {
    fn key(&self) -> &[u8; 32] {
        match self {
            PastBk::Own(k) | PastBk::Relayed(k) => k,
        }
    }
}

/// A past epoch taken for reading.
pub struct PastEpoch {
    pub group: Group,
    pub epoch: Epoch,
    pub ck: Zeroizing<[u8; 32]>,
    /// Taken by the walk from an anchor, not on the binding alone.
    pub anchored: bool,
}

/// Takes a past epoch's `CK` at its opening header (open choice 22):
/// `take_past_at` with no Join, under a `BK` the caller holds as its own
/// (`PastBk::Own`).
pub fn take_past(
    kind: GroupKind,
    id: &str,
    anchor: Option<&SignedHeader>,
    past: &PastIn,
    bk: &[u8; 32],
) -> Result<PastEpoch, Refusal> {
    take_past_at(kind, id, anchor, past, None, PastBk::Own(bk))
}

/// Whether `take_past_at` walks back from `anchor` for `header` (with its
/// epoch's `opening` when `header` is a Join): an anchor of the header's
/// generation at or after its epoch, or the very set the epoch's opening
/// names. Otherwise the header is taken on the binding alone, and only under
/// a `PastBk::Own`.
pub fn anchors(
    anchor: Option<&SignedHeader>,
    header: &SignedHeader,
    opening: Option<&SignedHeader>,
) -> bool {
    let h = header.header();
    let open = if h.kind.opens_epoch() {
        Some(header)
    } else {
        opening
    };
    match (anchor, open) {
        (Some(a), Some(open)) => {
            a.header().gen == h.gen && (h.epoch <= a.header().epoch || open.kh() == a.d())
        }
        _ => false,
    }
}

/// Takes a past epoch's `CK` (open choice 22). `past.header` is the
/// epoch's opening header, or, for a seat a Join added after it, one of the
/// epoch's Join headers with `opening` the epoch's opening header (a Join
/// header comes with it, an opening header without). `anchor` is the
/// keyholder header this device holds for the group (its floor's `kh`), if
/// any; it counts only in the past header's own generation and at or after
/// the keyholder header the epoch names (`anchors`). `bk` is the device's
/// bucket key for the leaf's version, from its row or welcome then (or the
/// version it ratcheted from), by how it came: on the binding alone only its
/// own counts. The caller checks that the epoch taken is the one it asked
/// for.
pub fn take_past_at(
    kind: GroupKind,
    id: &str,
    anchor: Option<&SignedHeader>,
    past: &PastIn,
    opening: Option<&SignedHeader>,
    bk: PastBk,
) -> Result<PastEpoch, Refusal> {
    let h = past.header.header();
    if h.group_kind != kind || h.group != id {
        return Err(Refusal::WrongGroup);
    }
    // The epoch's opening: the header itself, or the one a Join names
    let open = match (h.kind.opens_epoch(), opening) {
        (true, None) => past.header,
        (true, Some(_)) => {
            return Err(Refusal::Chain(
                "an opening header comes with no other opening",
            ))
        }
        (false, None) => {
            return Err(Refusal::Chain(
                "a past Join header comes with its epoch's opening",
            ))
        }
        (false, Some(o)) => {
            join_of(o, past.header)?;
            o
        }
    };
    let joined = (!h.kind.opens_epoch()).then_some(past.header);
    let g = Group::new(kind, id, h.gen)
        .map_err(|_| Refusal::Form("the group id has no valid shape"))?;
    // An anchor older than the past epoch's own set reaches it by no
    // backward walk: no anchor for that epoch.
    let anchored = match anchor.filter(|_| anchors(anchor, past.header, Some(open))) {
        Some(a) => {
            let set = walk_back(a, past.khs, open)?;
            if let Some(j) = joined {
                check_signer(j, Some(set), &|_| None)?;
            }
            true
        }
        None => {
            // The binding holds only for a key the relay could not choose
            if let PastBk::Relayed(_) = bk {
                return Err(Refusal::Walk(
                    "no anchor reaches the past epoch, and its BK is not the device's own",
                ));
            }
            if let Some(j) = joined {
                // The opening is bound by the seal (its `D` is `D_e`), and the
                // set it names by its own body
                let set = if open.header().kind.sets_keyholders() {
                    open
                } else {
                    let want = open.kh();
                    past.khs
                        .iter()
                        .find(|k| k.d() == want)
                        .ok_or(Refusal::Walk(
                            "the keyholder header the opening names did not come",
                        ))?
                };
                check_signer(j, Some(set), &|_| None)?;
            }
            false
        }
    };
    if !path_ok(&h.bucket_root, h.buckets, past.leaf, past.path) {
        return Err(Refusal::Chain(
            "the leaf is not in the header's bucket root",
        ));
    }
    let epoch = Epoch {
        e: h.epoch,
        d_e: open.d(),
    };
    let at = Version {
        b: past.leaf.b,
        v: past.leaf.v,
    };
    let ck = open_seal(&g, &epoch, at, bk.key(), past.seal).map_err(|_| Refusal::Confirm)?;
    // The opening's `confirm`, and a Join's own, which binds its `join`
    if !confirm_ok(&g, h.epoch, 0, &ck, &open.header().confirm) {
        return Err(Refusal::Confirm);
    }
    if joined.is_some() && !confirm_ok(&g, h.epoch, h.join, &ck, &h.confirm) {
        return Err(Refusal::Confirm);
    }
    Ok(PastEpoch {
        group: g,
        epoch,
        ck,
        anchored,
    })
}

/// A Join header of the epoch `open` opens (rule 3 as far as the opening
/// reaches, `check_link` folded over the Joins between): the same group and
/// generation, the same epoch, `open` its `epoch_parent`, the set `open`
/// stands on its `kh_parent`; and as no Join changes them, the opening's
/// gate and seeds, `exits_upto` not below the opening's. Its signer is the
/// caller's to check, against that set.
fn join_of(open: &SignedHeader, join: &SignedHeader) -> Result<(), Refusal> {
    let (o, j) = (open.header(), join.header());
    let bad = |why| Err(Refusal::Chain(why));
    if !o.kind.opens_epoch() {
        return bad("the opening a Join comes with opens no epoch");
    }
    if o.group_kind != j.group_kind || o.group != j.group || o.gen != j.gen {
        return bad("a Join and its opening are of one group and generation");
    }
    if o.epoch != j.epoch || j.epoch_parent != open.d() {
        return bad("a Join names its epoch's opening");
    }
    if j.kh_parent != open.kh() {
        return bad("a Join stands on its opening's keyholder set");
    }
    if j.gated != o.gated {
        return Err(Refusal::GatedChanged);
    }
    if (j.seed, j.seed_floor) != (o.seed, o.seed_floor) {
        return bad("the seed does not follow");
    }
    if j.exits_upto < o.exits_upto {
        return bad("exits_upto went back");
    }
    Ok(())
}

/// From the anchor back to the keyholder header the past epoch's opening
/// names, by `kh_parent` digests, at most 4096 links; that header, the
/// epoch's set. An opening that sets keyholders is itself the walk's end;
/// any other is checked against the set the walk reached (rule 2).
fn walk_back<'a>(
    anchor: &'a SignedHeader,
    khs: &'a [SignedHeader],
    past: &SignedHeader,
) -> Result<&'a SignedHeader, Refusal> {
    if !anchor.header().kind.sets_keyholders() {
        return Err(Refusal::Walk("the anchor is no keyholder header"));
    }
    let gen = anchor.header().gen;
    let target = past.kh();
    let mut cur = anchor;
    let mut links = khs.iter();
    let mut steps = 0;
    while cur.d() != target {
        if steps >= MAX_WALK {
            return Err(Refusal::Walk("more than 4096 links"));
        }
        let want = cur.header().kh_parent;
        if want == [0; 32] {
            return Err(Refusal::Walk(
                "the keyholder chain ends before the past epoch's",
            ));
        }
        let next = links
            .next()
            .ok_or(Refusal::Walk("the keyholder chain stops short"))?;
        let n = next.header();
        if next.d() != want || !n.kind.sets_keyholders() || n.gen != gen {
            return Err(Refusal::Walk(
                "a link is not the header its successor names",
            ));
        }
        cur = next;
        steps += 1;
    }
    if !past.header().kind.sets_keyholders() {
        check_signer(past, Some(cur), &|_| None)?;
    }
    Ok(cur)
}

#[cfg(test)]
mod tests;
