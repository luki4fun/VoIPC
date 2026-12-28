import { writable } from "svelte/store";

export interface PendingInvite {
  /** The server that sent it: accepting and declining go back there. */
  server: string;
  channel_id: number;
  channel_name: string;
  invited_by: string;
}

export const pendingInvites = writable<PendingInvite[]>([]);

/** The most cards of one server at once: each stays until it is answered. */
export const MAX_INVITES = 5;
/** The longest name on a card; the relay passes on longer ones. */
export const MAX_INVITE_NAME = 64;

const cut = (name: string) => (name.length > MAX_INVITE_NAME ? `${name.slice(0, MAX_INVITE_NAME)}…` : name);

/**
 * File an invite. One to a room that has a card already takes its place, and only `max` of
 * a server's stay, or a hostile one covers the window for every server open; another server's cards
 * are not touched. The card that goes is the oldest of whoever has most there, so one person's
 * many invites push out their own and nobody else's. `fresh` is whether to make a sound about it:
 * not for a card that was there, and for one that pushed out an only card or one's own only when
 * its server made none for a while (`quiet`): a hostile one gives every card another name.
 */
export function addInvite(list: PendingInvite[], invite: PendingInvite, quiet: boolean, max = MAX_INVITES): { list: PendingInvite[]; fresh: boolean } {
  const others = list.filter((i) => i.server !== invite.server || i.channel_id !== invite.channel_id);
  const card = { ...invite, channel_name: cut(invite.channel_name), invited_by: cut(invite.invited_by) };
  const next = [...others, card];
  let fresh = others.length === list.length;
  for (;;) {
    const cards = next.filter((i) => i.server === invite.server);
    if (cards.length <= max) return { list: next, fresh };
    const by = (i: PendingInvite) => cards.filter((c) => c.invited_by === i.invited_by).length;
    const most = Math.max(...cards.map(by));
    const gone = cards.find((i) => by(i) === most)!;
    next.splice(next.indexOf(gone), 1);
    fresh &&= quiet || (most > 1 && gone.invited_by !== card.invited_by);
  }
}
