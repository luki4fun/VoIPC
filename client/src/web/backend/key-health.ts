// Media on this connection that we cannot open (no key for its epoch or its sender, or a key
// that does not fit): from whom and since when, told to the page once it has lasted, and the
// room's keys asked again while it does. The desktop app's `network/key_health.rs`.

import type { Session } from "./session";

/** Media from someone that does not open for this long is told: longer than a join's seat or a
 *  switch of epochs takes to arrive (a room's join batch is 250 ms, a switch 300 ms). */
export const UNREADABLE_AFTER_MS = 3000;
/** While it lasts the room's keys are asked again this often (the fetch has its own pace). */
export const ASK_EVERY_MS = 5000;
/** Someone whose media that did not open stopped coming (they left, went silent, turned their
 *  camera off) is unreadable no more after this long. */
export const QUIET_AFTER_MS = 4000;

interface Sender {
  since: number;
  last: number;
  told: boolean;
}

/** What a report changed: who is told moved (the page hears the whole list), the room's keys
 *  are due another ask. */
export interface Moved {
  told: boolean;
  ask: boolean;
}

/** Whose media does not open, by the clock handed in. No IO: `KeyHealth` carries it out. */
export class Unreadable {
  private senders = new Map<number, Sender>();
  private asked: number | null = null;

  /** A packet of `user`'s did not open. */
  failed(user: number, now: number): Moved {
    let s = this.senders.get(user);
    if (!s) {
      s = { since: now, last: now, told: false };
      this.senders.set(user, s);
    }
    s.last = now;
    const lasted = now - s.since >= UNREADABLE_AFTER_MS;
    const told = lasted && !s.told;
    if (told) s.told = true;
    const ask = lasted && (this.asked === null || now - this.asked >= ASK_EVERY_MS);
    if (ask) this.asked = now;
    return { told, ask };
  }

  /** A packet of `user`'s opened: whether they were told unreadable. */
  opened(user: number): boolean {
    const s = this.senders.get(user);
    if (!s) return false;
    this.senders.delete(user);
    return s.told;
  }

  /** Those whose media that did not open stopped coming: whether anyone told goes. */
  sweep(now: number): boolean {
    let told = false;
    for (const [user, s] of this.senders) {
      if (now - s.last < QUIET_AFTER_MS) continue;
      told ||= s.told;
      this.senders.delete(user);
    }
    return told;
  }

  /** Another room, or none: whether anyone was told. */
  forget(): boolean {
    this.asked = null;
    const told = [...this.senders.values()].some((s) => s.told);
    this.senders.clear();
    return told;
  }

  /** Whether `user` is told unreadable: nothing is asked of a sender whose media does not open
   *  (a keyframe, a loss report), since no answer of theirs would. */
  isTold(user: number): boolean {
    return this.senders.get(user)?.told ?? false;
  }

  /** Those told, lowest id first. */
  told(): number[] {
    return [...this.senders].filter(([, s]) => s.told).map(([user]) => user).sort((a, b) => a - b);
  }

  get empty(): boolean {
    return this.senders.size === 0;
  }
}

/** One connection's: the media modules report to it, it tells the page (`media-unreadable`, the
 *  whole list each time) and asks the room's keys (`gk.ts` `voiceUnreadable`). */
export class KeyHealth {
  private readonly state = new Unreadable();
  private sweeper: ReturnType<typeof setInterval> | null = null;
  private readonly s: Session;

  // No parameter property: node's type stripping, which runs this file's test, takes none
  constructor(s: Session) {
    this.s = s;
  }

  /** A packet of `user`'s did not open (`why`, for the console: no key, or a key that failed).
   *  `user` 0: its header named nobody. */
  failed(user: number, why: string): void {
    if (user === 0) return;
    const moved = this.state.failed(user, performance.now());
    if (moved.told) {
      console.warn(`media from ${user} does not open (${why}): the room's keys are asked again`);
      this.tell();
    }
    if (moved.ask) this.s.gk.voiceUnreadable();
    this.sweeper ??= setInterval(() => this.sweep(), 1000);
  }

  /** A packet of `user`'s opened. */
  opened(user: number): void {
    if (this.state.empty) return;
    if (this.state.opened(user)) this.tell();
    this.rest();
  }

  /** Another room, or none, or the connection's end. */
  forget(): void {
    if (this.state.forget()) this.tell();
    this.rest();
  }

  /** Whether `user`'s media is told unreadable. */
  isTold(user: number): boolean {
    return this.state.isTold(user);
  }

  private sweep(): void {
    if (this.s.ended) return this.forget();
    if (this.state.sweep(performance.now())) this.tell();
    this.rest();
  }

  private rest(): void {
    if (!this.state.empty || this.sweeper === null) return;
    clearInterval(this.sweeper);
    this.sweeper = null;
  }

  private tell(): void {
    this.s.emit("media-unreadable", { users: this.state.told() });
  }
}
