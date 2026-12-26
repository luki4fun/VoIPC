// What a message in a channel does to this person: the count on the channel's
// row, the sound, and the system notification. Each person's own choice per
// channel, kept on their device: the relay is told nothing, and it cannot know
// which messages are for whom anyway.
// Pure, for notify-rules.test.ts.

export type NotifyLevel = "all" | "mentions" | "nothing";

/** Whether a page says its person has it in front of them. A WebView behind HOME goes on saying
 *  it has focus: only `hidden` tells. */
export function pageInView(page: { hidden: boolean; hasFocus(): boolean }): boolean {
  return !page.hidden && page.hasFocus();
}

/** Whether a pointer over a toast holds its clock: a mouse, which also says when it has left.
 *  A tap says nothing of the kind, and the toast would stay until the next tap elsewhere. */
export function holdsToast(pointerType: string): boolean {
  return pointerType === "mouse";
}

/** Above this many members, a channel nobody chose a level for asks only for what
 *  is for you: a sound for each of a thousand people's messages is no use to anybody. */
export const QUIET_ABOVE_MEMBERS = 50;

/** The level chosen, or the one for a channel of this size. One the server asks everyone to
 *  follow asks only for what is for you, whatever its size: nobody chose to hear all of it. */
export function levelOf(chosen: NotifyLevel | undefined, members: number, autoFollowed = false): NotifyLevel {
  return chosen ?? (autoFollowed || members > QUIET_ABOVE_MEMBERS ? "mentions" : "all");
}

export function nextLevel(level: NotifyLevel): NotifyLevel {
  return level === "all" ? "mentions" : level === "mentions" ? "nothing" : "all";
}

export function levelTitle(level: NotifyLevel): string {
  return level === "all"
    ? "A sound and a count for every message here, a notification for replies and mentions. Click for only what is for you."
    : level === "mentions"
      ? "Notifying you only of replies and mentions here. Click for nothing."
      : "No notifications from here. Click for every message.";
}

/**
 * What one message does.
 *
 * `forMe` still sounds on "mentions" where "all" would: the system notification
 * shows only while the window is unfocused, so a mention would otherwise arrive
 * in silence while another channel is on screen.
 */
export function arrival(
  level: NotifyLevel,
  m: { mine: boolean; onScreen: boolean; forMe: boolean },
): { count: boolean; sound: boolean; os: boolean } {
  if (level === "nothing") return { count: false, sound: false, os: false };
  const wanted = level === "all" || m.forMe;
  // What you wrote yourself is not news to you, forwarded into another channel or from your
  // other device, as `dmCountsUnread` has it for direct messages (W3-26)
  return {
    count: !m.onScreen && wanted && !m.mine,
    sound: !m.onScreen && wanted && !m.mine,
    os: m.forMe && !m.mine,
  };
}

/** The conversation a system notification is about, on the server at `server`. */
export interface NotePlace {
  server: string;
  kind: "channel" | "dm";
  name: string;
}

/** The number a conversation's notifications go by: the same each time, so that a later one takes
 *  the place of the one before on Android, and reading it can take it away. A positive i32. */
export function noteId(place: NotePlace): number {
  let hash = 0x811c9dc5;
  for (const ch of `${place.kind}/${place.server}/${place.name}`) hash = Math.imul(hash ^ ch.codePointAt(0)!, 0x01000193);
  return (hash & 0x7fffffff) || 1;
}
