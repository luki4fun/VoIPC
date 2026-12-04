// Where people are in a proximity channel: positions in and out, the listener, the gains they
// make in the mixer, and the spatial test. voice/spatial.rs does the same on the desktop.

import { wasm } from "./wasm";
import {
  DEFAULT_RANGE,
  FLAT,
  MAX_MUFFLE,
  defaultListener,
  defaultSource,
  gains as spatialGains,
  testSource,
  testVoiceFrame,
  type Gains,
  type Listener,
  type ProximityMode,
  type Source as SpatialSource,
} from "../../lib/spatial";
import { SCREEN_AUDIO_FLAG, type SpatialApi } from "./types";
import type { AudioEngine } from "./audio";

/** Re-announce even an unmoved position this often, so late joiners converge. */
const POSITION_KEEPALIVE_MS = 1_000;

/**
 * Mixer key of the settings panel's spatial test: above any session id and
 * clear of SCREEN_AUDIO_FLAG, so it collides with no real source.
 */
const SPATIAL_TEST_KEY = 0x7fff_fffe;

/** Frames kept queued ahead of the worklet (its jitter buffer wants 2 to start). */
const SPATIAL_TEST_LEAD = 3;

const SPATIAL_TEST_TICK_MS = 20;

/** The settings panel's spatial test while it runs (app_state.rs SpatialTest). */
interface SpatialTest {
  mode: ProximityMode;
  /** Wall clock the orbit started: what the gains and the panel's label use. */
  startedMs: number;
  /** Audio clock at the same moment: what frame scheduling uses. */
  startedAt: number;
  sample: number;
  sequence: number;
  posted: number;
  timer: ReturnType<typeof setInterval>;
}

/** A finite number in [lo, hi], or `fallback` (commands.rs does the same). */
function finite(v: number | undefined, fallback: number, lo: number, hi: number): number {
  const n = v == null || !Number.isFinite(v) ? fallback : v;
  return Math.min(Math.max(n, lo), hi);
}

export class Spatial implements SpatialApi {
  readonly a: AudioEngine;

  constructor(a: AudioEngine) {
    this.a = a;
  }

  // Proximity chat. Mirrors SpatialState in client/src-tauri/src/app_state.rs:
  // positions are local, only "sync my position" puts ours on the wire.
  proximity: ProximityMode = "off";

  spatialEnabled = true;

  screenAudioSpatial = true;

  positionSync = false;

  private listener: Listener = defaultListener();

  positions = new Map<number, SpatialSource>();

  private positionSequence = 0;

  beaconTimer: ReturnType<typeof setInterval> | null = null;

  /** Our position moved since the last beacon. */
  private positionDirty = false;

  private positionSentAt = 0;

  private spatialTest: SpatialTest | null = null;

  /**
   * The current channel's proximity mode changed (an admin or the creator
   * switched it). Turning it off drops every placement.
   */
  setProximityMode(proximity: ProximityMode): void {
    if (proximity === this.proximity) return;
    this.proximity = proximity;
    if (proximity === "off") {
      this.positionSync = false;
      this.clearPositions();
    }
    this.pushSpatialGains();
    // Same payload shape as network.rs, channel included
    const c = this.a.ctx;
    c?.emit("proximity-mode", { channel_id: c.channelId, mode: proximity });
  }

  /** Place another user, or remove their placement when `pos` is null. */
  setUserPosition(
    userId: number,
    pos: [number, number, number] | null,
    opts?: { range?: number; volume?: number; muffle?: number; direct?: boolean },
  ): void {
    if (!pos) {
      this.positions.delete(userId);
    } else {
      // A NaN would make every gain NaN and, through the worklet's filter
      // state, silence that source for good (commands.rs rejects it too)
      if (!pos.every(Number.isFinite)) return;
      this.positions.set(userId, {
        pos,
        range: finite(opts?.range, DEFAULT_RANGE, 0.01, Number.MAX_VALUE),
        volume: finite(opts?.volume, 1, 0, 2),
        muffle: Math.min(Math.max(opts?.muffle ?? 0, 0), MAX_MUFFLE),
        direct: opts?.direct ?? false,
      });
    }
    this.pushSpatialGains();
  }

  /** Move ourselves, and share the position when syncing is on. */
  setOwnPosition(pos: [number, number, number], fwd?: [number, number]): void {
    if (!pos.every(Number.isFinite)) return;
    const f = fwd ?? [0, 1];
    const len = Math.hypot(f[0], f[1]);
    this.listener = {
      pos,
      fwd: Number.isFinite(len) && len > 1e-6 ? [f[0] / len, f[1] / len] : [0, 1],
    };
    this.pushSpatialGains();
    // The beacon tick sends it within 100 ms. Sending here would put one
    // datagram on the wire per pointer event, ten times what the server relays.
    this.positionDirty = true;
  }

  /** Start or stop sharing our own position with the channel. */
  setPositionSync(enabled: boolean): void {
    this.positionSync = enabled;
    if (enabled) {
      // Everyone else's placement was our local guess until now
      this.positions.clear();
      this.pushSpatialGains();
      this.positionDirty = true;
    }
  }

  /**
   * Forget every placement (room reset, or a game disconnecting). Goes
   * through the normal push, which sends an empty list — a `spatial-clear`
   * would also drop the settings panel's test for a frame.
   */
  clearPositions(): void {
    this.positions.clear();
    this.listener = defaultListener();
    this.pushSpatialGains();
  }

  setSpatialSetting(key: string, value: boolean): void {
    if (key === "spatial_audio") this.spatialEnabled = value;
    else if (key === "screen_audio_spatial") this.screenAudioSpatial = value;
    this.pushSpatialGains();
  }

  /** A peer shared their position (encrypted position beacon, type 0x06). */
  onPositionPacket(bytes: Uint8Array): void {
    const c = this.a.ctx;
    if (!c?.mediaKeys.hasChannel(c.channelId)) return;
    // While we are not syncing, our own layout of the room is authoritative
    if (!this.positionSync) return;
    let info;
    try {
      info = wasm().decryptPositionPacket(c.mediaKeys, c.channelId, bytes);
    } catch {
      return;
    }
    const existing = this.positions.get(info.session_id);
    const pos: [number, number, number] = [info.x, info.y, info.z];
    this.positions.set(info.session_id, existing ? { ...existing, pos } : defaultSource(pos));
    this.pushSpatialGains();
    c.emit("user-position", { user_id: info.session_id, x: info.x, y: info.y, z: info.z });
  }

  sendPositionBeacon(): void {
    // Unreliable datagrams, and members who join later missed every earlier
    // one — the keepalive is what makes the room converge.
    if (!this.positionSync || this.proximity === "off") return;
    const now = performance.now();
    if (!this.positionDirty && now - this.positionSentAt < POSITION_KEEPALIVE_MS) return;
    this.positionDirty = false;
    this.positionSentAt = now;
    this.sendPosition(this.listener.pos);
  }

  private sendPosition(pos: [number, number, number]): void {
    const c = this.a.ctx;
    if (!c?.mediaKeys.hasChannel(c.channelId)) return;
    try {
      const packet = wasm().buildPositionPacket(
        c.mediaKeys,
        c.sessionId,
        this.positionSequence++,
        pos[0],
        pos[1],
        pos[2],
      );
      c.sendDatagram(packet);
    } catch (e) {
      console.error("failed to send position:", e);
    }
  }

  /**
   * Recompute every source's stereo gains and hand them to the worklet. An
   * empty list clears the worklet's map, so this is also how placements are
   * dropped — the settings panel's test keeps its own gains through that.
   */
  pushSpatialGains(mixer: AudioWorkletNode | null = this.a.mixerNode): void {
    if (!mixer) return;
    const entries: [number, number, number, number][] = [];
    const push = (key: number, g: Gains) => entries.push([key, g.l, g.r, g.lpA]);
    if (this.proximity !== "off" && this.spatialEnabled) {
      for (const [userId, src] of this.positions) {
        const g = spatialGains(this.proximity, this.listener, src);
        push(userId, g);
        // A share's audio follows its sharer, unless the viewer turned that off
        push((userId | SCREEN_AUDIO_FLAG) >>> 0, this.screenAudioSpatial ? g : FLAT);
      }
    }
    // The test has its own mode and runs in any channel, the lobby included
    const test = this.spatialTest;
    if (test) {
      const t = (performance.now() - test.startedMs) / 1000;
      push(
        SPATIAL_TEST_KEY,
        this.spatialEnabled
          ? spatialGains(test.mode, defaultListener(), testSource(test.mode, t))
          : FLAT,
      );
    }
    mixer.port.postMessage({ type: "spatial", gains: entries });
  }

  /**
   * A synthetic voice orbits the listener through the real worklet, so what
   * the user hears is what proximity chat does. No session needed: the audio
   * graph stands on its own, like the mic test.
   */
  async startSpatialTest(mode: ProximityMode): Promise<void> {
    if (mode === "off") throw new Error("Pick 2d or 3d");
    const ac = await this.a.ensureGraph();
    const previous = this.spatialTest;
    if (previous) clearInterval(previous.timer);
    // Switching modes keeps the generator phase and the sequence: no click
    this.spatialTest = {
      mode,
      startedMs: performance.now(),
      startedAt: ac.currentTime,
      sample: previous?.sample ?? 0,
      sequence: previous?.sequence ?? 0,
      posted: 0,
      timer: setInterval(() => this.spatialTestTick(), SPATIAL_TEST_TICK_MS),
    };
    this.spatialTestTick();
  }

  private spatialTestTick(): void {
    const test = this.spatialTest;
    const ac = this.a.audioContext;
    if (!test || !this.a.mixerNode || !ac) return;
    // Scheduled against the audio clock, not the timer: a throttled or late
    // timer posts the backlog at once instead of drifting, and a suspended
    // context (autoplay policy) does not pile frames up at all.
    const due = Math.floor((ac.currentTime - test.startedAt) * 50) + SPATIAL_TEST_LEAD;
    while (test.posted < due) {
      const pcm = testVoiceFrame(test.sample);
      test.sample += pcm.length;
      test.posted++;
      this.a.mixerNode.port.postMessage(
        { type: "frame", source: SPATIAL_TEST_KEY, sequence: test.sequence++, pcm },
        [pcm.buffer],
      );
    }
    this.pushSpatialGains(); // the orbit moved
  }

  stopSpatialTest(): void {
    const test = this.spatialTest;
    if (!test) return;
    clearInterval(test.timer);
    this.spatialTest = null;
    if (this.a.mixerNode) {
      // One frame faded to silence: cutting mid-syllable would click
      const pcm = testVoiceFrame(test.sample);
      for (let i = 0; i < pcm.length; i++) pcm[i] *= 1 - i / pcm.length;
      this.a.mixerNode.port.postMessage(
        { type: "frame", source: SPATIAL_TEST_KEY, sequence: test.sequence, pcm },
        [pcm.buffer],
      );
      this.a.mixerNode.port.postMessage({ type: "eot", source: SPATIAL_TEST_KEY });
    }
    // No gain push: the worklet keeps the last gains for the buffered tail,
    // and the next push (any placement change) drops the key.
  }
}
