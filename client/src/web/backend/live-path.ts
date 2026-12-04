// The live path on one connection: what voipc_crypto's ChannelKeying says each frame comes to,
// carried out, and the frames it holds back, run when their turn comes on its clock.
// network/live.rs does the same on the desktop.

import type { LiveOut } from "./wasm";
import { gkRuns, LivePump } from "./live";
import type { Session } from "./session";

/** The live path's clock (`ChannelKeying::live_tick`). */
const LIVE_TICK_MS = 1_000;

export class LivePath {
  readonly s: Session;

  constructor(s: Session) {
    this.s = s;
  }

  private clock: ReturnType<typeof setInterval> | undefined;

  /** Its clock runs from the sign-in's end to the connection's. */
  start(): void {
    this.clock = setInterval(() => this.tick(), LIVE_TICK_MS);
  }

  stop(): void {
    clearInterval(this.clock);
  }

  /** Key frames, one in the queue at a time (live.ts). */
  readonly pump = new LivePump({
    nextFrame: (inCall) => this.s.signal.liveNextFrame(inCall),
    send: (frame) => this.s.sendRaw(frame),
    queued: () => this.s.controlQueued(),
    inCall: () => this.s.inCall(),
    // A wrap in a session kept from before names its peer's identity only now
    checked: () => this.s.e2e.checkSeen(),
    over: () => this.s.ended,
  });

  /** One frame of the live path, through `ChannelKeying`, and whatever it says to do. */
  frame(payload: Uint8Array): void {
    const out = this.s.signal.liveFrame(this.s.channelId, payload);
    // Channels newly followed: keep their logs, all in one frame, and read what they kept.
    const logOf = (channelId: number) => this.s.roster.channels.find((c) => c.channel_id === channelId)?.log;
    for (const channelId of out.gated) {
      const log = logOf(channelId);
      if (log) this.s.account?.noteGatedLog(log);
    }
    const logs = [...out.entered].map(logOf);
    this.s.account?.enterMany(this.s, logs.filter((log): log is string => !!log));
    this.run(out);
  }

  /** What the live path asked for: the pins checked first, then its frames and events
   *  (network.rs run_live). */
  run(out: LiveOut): void {
    this.s.account?.noteGatedPeople(out.gated_people);
    for (const seen of out.seen) {
      this.s.account?.notePerson(this.s, seen.user_id, seen.account, seen.name);
      if (seen.identity) this.s.account?.checkIdentity(this.s, seen.user_id, seen.identity);
    }
    for (const { user_id, key } of out.check) this.s.account?.checkIdentity(this.s, user_id, key);
    for (const frame of out.send) this.s.sendRaw(frame);
    for (const { name, payload } of out.emit) this.s.emit(name, payload);
    for (const userId of out.made) this.s.e2e.markEstablished(userId);
    for (const userId of out.gone) this.s.e2e.establishedSessions.delete(userId);
    if (out.work) this.pump.wake();
  }

  /** A second's work: posts and rounds that ran out, and old session keys going. */
  private tick(): void {
    if (this.s.ended) return;
    try {
      this.run(this.s.signal.liveTick());
    } catch (e) {
      console.warn("the live path's tick failed:", e);
    }
    if (gkRuns(this.s.gk.path)) this.s.gk.run(() => this.s.signal.gkTick());
  }

  /** A person's answer to `key-job-ask`: go on with it, or drop what waits behind it. */
  keyJobAnswer(channelId: number, go: boolean): void {
    this.run(this.s.signal.liveAnswerJob(channelId, go));
  }
}
