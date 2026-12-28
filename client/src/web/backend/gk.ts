// The group epoch key on one connection (plan 3i): what voipc_crypto's GroupKeying hands back
// (`GkOut`) carried out, the channels it tracks, and this browser's copy of its counters.
// gk_net.rs does the same on the desktop.

import { getConfig } from "./config";
import { wasm, type GkOut } from "./wasm";
import { gkVoiceRoom } from "./types";
import { GkPump, gkPathAfter, gkPosts, gkRuns, yieldTask, type GkPath } from "./live";
import { mirrorOf, saveMirror } from "./gk-mirror";
import { keptGk } from "./kept";
import { uploadClock, pageVisible } from "./page";
import type { Session } from "./session";

/** A keyholder's build runs in steps this long, shorter in a call: the page thread
 *  paints and feeds the mic (plan 3b). Hidden too, where it holds text keys only as the
 *  fallback (choice 31). */
const GK_STEP_MS = 8;
const GK_STEP_CALL_MS = 2;
/** An account's group-key counters go to this browser's store this long after they moved
 *  (gk-mirror.ts): one write for a burst of frames. Sooner when the page goes or hides. */
const GK_MIRROR_MS = 1_000;

/** Fields of a decoded ServerMessage variant. */
type Body = Record<string, any>;

export class Gk {
  readonly s: Session;

  constructor(s: Session) {
    this.s = s;
  }

  /** Whether this relay uses the group key, as far as it said (live.ts `gkPathAfter`). */
  path: GkPath = "none";

  /** Text channels we follow (`TextJoined`), and the channels the group key tracks. */
  private readonly followed = new Set<number>();

  private readonly tracked = new Set<number>();

  private building = false;

  /** The relay's `GroupKeys` was taken: once a connection (gk_net.rs `on_group_keys`). */
  private begun = false;

  /** A signed-in connection's row in this browser's store of group-key counters
   *  (gk-mirror.ts), and the timer of its next write. */
  private mirrorKey: string | null = null;

  private mirrorTimer: ReturnType<typeof setTimeout> | undefined;

  /** A keyholder's uploads (live.ts). */
  private readonly pump = new GkPump({
    nextFrame: (inCall) => this.s.signal.gkNextFrame(inCall),
    send: (frame) => this.s.sendRaw(frame),
    writable: () => uploadClock.until(() => this.s.controlWritten()),
    inCall: () => this.s.inCall(),
    over: () => this.s.ended,
  });

  handleGroupKeys(b: Body): void {
    // A second one changes nothing: what the page kept was handed over at the first
    if (this.begun) return;
    this.begun = true;
    // The relay's run, for the front end's reconnect: a room is the same room only on the
    // same run (dive 6 F6, lib/rejoin-rules.ts `rejoinsVoice`). Said whatever the key does
    this.s.emit("relay-run", { run: Array.from(b.run as number[], (x) => x.toString(16).padStart(2, "0")).join("") });
    // Right after Authenticated: whether this relay uses the group key (plan 3i)
    if (!gkRuns(this.path)) return;
    const kept = keptGk.take(this.s.server, this.s.account?.accountHex() ?? "");
    const help = getConfig().help_hold_keys ?? true;
    // What this browser kept of the account's counters past its pages, read before the
    // sign-in (account.ts): a relay that withholds the vault's pages does not take them
    this.mirrorKey = this.s.account?.mirrorKey() ?? null;
    const mirror = this.mirrorKey ? mirrorOf(this.mirrorKey) : undefined;
    this.run(() =>
      this.s.signal.gkStart(b.on, Uint8Array.from(b.run), Number(b.clock), help, pageVisible(), this.s.inCall(), kept, mirror),
    );
    this.trackAll();
  }

  /** What a call of the group key asked for (network.rs `run_gk_frame`): its frames and
   *  events, the voice keys into this connection's ring, a keyholder's build and uploads. */
  run(call: () => GkOut | undefined): void {
    let out: GkOut | undefined;
    try {
      out = call();
    } catch (e) {
      console.warn("the group key:", e);
      return;
    }
    if (!out) return;
    // Who posted, against the pins first (`LivePath.run`)
    for (const s of out.seen) this.s.account?.notePerson(this.s, s.user_id, s.account, s.name);
    for (const frame of out.send) this.s.sendRaw(frame);
    for (const { name, payload } of out.emit) this.s.emit(name, payload);
    // A kept read's stored messages and the read cursors go through the account's own run,
    // which marks a replay and writes the cursors: any call of it carries them (account.rs
    // `out`), and an empty roster is the one that says nothing else
    if (out.held) this.s.account?.noteRoster(this.s, []);
    // The room's keys, from its epoch key: `media-key-installed` as for a key a member handed
    // over, so the UI's "waiting for the key" line goes
    if (out.voice && this.s.signal.gkVoiceInto(this.s.mediaKeys, this.s.channelId)) {
      this.s.emit("media-key-installed", { channel_id: this.s.channelId, key_id: this.s.mediaKeys.keyId ?? 0 });
    }
    if (out.build) void this.build();
    if (out.kept) this.mirrorSoon();
    this.pump.wake();
  }

  /** The account's counters moved: to this browser's store in a moment (`GK_MIRROR_MS`). */
  private mirrorSoon(): void {
    if (this.mirrorTimer !== undefined || !this.mirrorKey || this.s.ended) return;
    this.mirrorTimer = setTimeout(() => this.mirrorSave(), GK_MIRROR_MS);
  }

  /** The account's counters to this browser's store now, where they moved since the last
   *  (`gkMirror`): sealing and writing them run after this returns, and hold up no frame. */
  mirrorSave(): void {
    clearTimeout(this.mirrorTimer);
    this.mirrorTimer = undefined;
    const key = this.mirrorKey;
    if (!key) return;
    let bytes: Uint8Array | undefined;
    try {
      bytes = this.s.signal.gkMirror();
    } catch (e) {
      console.warn("the group key's counters:", e);
      return;
    }
    if (bytes) void saveMirror(key, bytes, (stored, ours) => wasm().gkMirrorMerge(stored, ours));
  }

  /** This connection is `name`'s and its device is forgotten: its counters go to this
   *  browser's store no more (a write already asked still lands, and `forgetMirror` waits for
   *  it). The row it wrote them under, or null when it is another's or keeps none. */
  mirrorForget(name: string): string | null {
    const key = this.mirrorKey;
    // The row is `relay|name`, and a relay's id is hex: what follows the first "|" is the name
    if (!key || key.slice(key.indexOf("|") + 1) !== name) return null;
    clearTimeout(this.mirrorTimer);
    this.mirrorTimer = undefined;
    this.mirrorKey = null;
    return key;
  }

  /** A keyholder's build, in steps with the page yielded between them (plan 3b). */
  private async build(): Promise<void> {
    if (this.building) return;
    this.building = true;
    try {
      while (!this.s.ended) {
        const out = this.s.signal.gkBuildStep(this.s.inCall() || !pageVisible() ? GK_STEP_CALL_MS : GK_STEP_MS);
        if (!out) return;
        this.run(() => out);
        await yieldTask();
      }
    } catch (e) {
      console.warn("a keyholder's build stopped:", e);
    } finally {
      this.building = false;
    }
  }

  /** Media came in the room we stand in that we hold no key for, for longer than a join or a
   *  switch of epochs takes (`key-health.ts`): the room's head is asked again. A seat the relay
   *  took out while we stayed in the room comes back so (gk_net.rs `voice_unreadable`). */
  voiceUnreadable(): void {
    const channelId = this.s.channelId;
    if (channelId === 0 || !gkRuns(this.path)) return;
    console.info(`the room's keys are asked again: media came in ${channelId} that does not open`);
    this.run(() => this.s.signal.gkVoiceUnreadable(channelId));
  }

  /** The channels the group key tracks: the text channels we follow and the room we stand
   *  in, each as the list last said. The same channel again keeps its keys. */
  trackAll(): void {
    if (!gkRuns(this.path)) return;
    const want = new Set(this.followed);
    if (this.s.channelId !== 0) want.add(this.s.channelId);
    for (const channelId of [...this.tracked]) {
      if (want.has(channelId) && this.s.roster.channels.some((c) => c.channel_id === channelId)) continue;
      this.tracked.delete(channelId);
      this.run(() => this.s.signal.gkUntrack(channelId));
    }
    for (const c of this.s.roster.channels) {
      if (!want.has(c.channel_id)) continue;
      this.tracked.add(c.channel_id);
      this.run(() => this.s.signal.gkTrack(c.channel_id, c.text, c.log ?? "", c.anonymous, c.hide_members, this.s.isAdmin));
    }
  }

  /** A voice room whose keys come from the group key: none of the old key paths runs for it,
   *  out or in (types.ts `gkVoiceRoom`). */
  room(channelId: number): boolean {
    return gkVoiceRoom(gkPosts(this.path), this.s.roster.isTextChannel(channelId));
  }

  /** What the account's own calls said for the group key. */
  news(): void {
    if (this.s.account && gkRuns(this.path)) this.run(() => this.s.signal.gkNews());
  }

  /** The page shown or hidden, a call begun or ended (plan 3g). */
  pageState(): void {
    if (gkRuns(this.path)) this.run(() => this.s.signal.gkVisibility(pageVisible(), this.s.inCall()));
  }

  /** The connection ends. */
  end(): void {
    // Held posts are given up, and the floors stay for the next connection to this relay
    if (gkRuns(this.path)) this.run(() => this.s.signal.gkEnd());
    const floors = this.s.signedIn ? this.s.signal.gkKeep() : undefined;
    if (floors) keptGk.put(this.s.server, this.s.account?.accountHex() ?? "", floors);
    this.mirrorSave();
    this.mirrorKey = null;
  }

  /** What a message from the relay says of the group key (live.ts `gkPathAfter`). */
  heard(tag: string, on: boolean | undefined): void {
    this.path = gkPathAfter(this.path, tag, on);
  }

  /** We follow the text channel `channelId` now (`TextJoined`). */
  follow(channelId: number): void {
    this.followed.add(channelId);
  }

  /** We follow `channelId` no more: refused, left or gone. */
  unfollow(channelId: number): void {
    this.followed.delete(channelId);
  }

  /** "Help hold keys", switched while connected. */
  setVolunteer(on: boolean): void {
    if (gkRuns(this.path)) this.run(() => this.s.signal.gkSetVolunteer(on));
  }
}
