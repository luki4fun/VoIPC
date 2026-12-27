// Our own share in the browser (share.ts) with the page's handlers (lib/events/share.ts) and the
// command table between them as in the browser: whoever ends the share, its capture closes, a new
// one can start, and what we watch goes on. The browser's picker, the encoder probe and the audio
// engine are stand-ins; a track is a stand-in that counts its stops.

import { beforeEach, test } from "node:test";
import assert from "node:assert/strict";
import { registerHooks } from "node:module";

const { invoked } = await import("../../lib/stores/node-stores.mjs");
const SERVER = "relay.example:9987";
const world = { probe: async () => ({ codec: "H264", webCodec: "avc1.42E01F" }), onSound: null as any };
Object.assign(globalThis, { __world: world });
const STAND_INS: Record<string, string> = {
  "wasm.ts": "export const wasm = () => ({});",
  "session.ts": "export {};",
  "sessions.ts": "export const sessionFor = () => null;",
  "call.ts": "export const voiceSession = () => ({ watch: {} });",
  "video.ts": "export const video = {};",
  "audio.ts": `export const audio = { mixer: {}, screenAudio: {
    startScreenAudio() {}, stopScreenAudio() {}, setViewers() {}, noteLoss() {} } };`,
  "capture.ts": "export class Capture {} export const SAMPLE_RATE = 48000, FRAME_US = 20000;",
  "video-encode.ts": `
    export const pickEncoder = () => globalThis.__world.probe();
    export const stopStream = (s) => s.getTracks().forEach((t) => t.stop());
    export const ENCODER_CANDIDATES = [], hasTrackProcessor = () => false;
    export const closeEncoder = () => {}, drawnAt = () => null, frameOf = () => null;
    export const playing = () => null, readTrack = () => null, shareEncoderConfig = () => ({});`,
};
registerHooks({
  load(url, context, next) {
    const source = STAND_INS[/\/web\/backend\/([a-z-]+\.ts)$/.exec(url)?.[1] ?? ""];
    return source === undefined ? next(url, context) : { format: "module", source, shortCircuit: true };
  },
});
Object.assign(globalThis, { VideoEncoder: class {}, VideoFrame: class {} });
const { share } = await import("./share.ts");
const { ScreenAudio } = await import("./screen-audio.ts");
const { shareCommands } = await import("./commands/share.ts");
const { subscribe } = await import("./events.ts");
const { shareListeners, shareAppListeners } = await import("../../lib/events/share.ts");
const { voice } = await import("../../lib/stores/channels.ts");
const { currentFrame, isSharingScreen, screenAudioEnabled, watchingUserId } = await import("../../lib/stores/screenshare.ts");
const { notifications } = await import("../../lib/stores/notifications.ts");
const { get } = await import("svelte/store");

// The page's `invoke` reaches the browser's commands, as in main.ts
Object.assign(globalThis, { __answer: (command: string, args: any) => shareCommands[command]?.(args ?? {}) });
// ... and the backend's events the page's tables
const app = shareAppListeners as Record<string, (e: { payload: unknown }) => void>;
for (const name of Object.keys(app)) subscribe(name, (payload) => app[name]({ payload }));
const toPage = (name: string, payload?: unknown) =>
  (shareListeners as Record<string, (server: string, p: unknown) => void>)[name]?.(SERVER, payload);

/** What the browser's picker hands out: one picture track. */
function capture() {
  const track = {
    readyState: "live",
    stops: 0,
    ended: null as null | (() => void),
    stop() {
      this.readyState = "ended";
      this.stops++;
    },
    addEventListener(_: string, fn: () => void) {
      this.ended = fn;
    },
    /** The browser's own "Stop sharing" bar, or the shared window closing. */
    endedByTheBrowser() {
      this.readyState = "ended";
      this.ended?.();
    },
  };
  return { track, getVideoTracks: () => [track], getAudioTracks: () => [], getTracks: () => [track] };
}

let captures: ReturnType<typeof capture>[] = [];
let sent: any[] = [];
const kinds = () => sent.map((m) => (typeof m === "string" ? m : Object.keys(m)[0]));
const toasts = () => get(notifications).map((n: { message: string }) => n.message);
const settle = () => new Promise((r) => setTimeout(r, 0));

/** The page's share button, as the source picker presses it. */
async function startSharing(): Promise<void> {
  await share.start(720, 30);
  isSharingScreen.set(true);
}

beforeEach(() => {
  share.detach();
  captures = [];
  sent = [];
  notifications.set([]);
  world.probe = async () => ({ codec: "H264", webCodec: "avc1.42E01F" });
  Object.defineProperty(navigator, "mediaDevices", {
    value: {
      getDisplayMedia: async () => {
        captures.push(capture());
        return captures.at(-1);
      },
    },
    configurable: true,
  });
  share.attach({ channelId: 5, sendControl: (m: unknown) => void sent.push(m), emit: toPage } as any);
  voice.set({ server: SERVER, channelId: 5 });
  // Somebody else's share is on screen all along
  watchingUserId.set(7);
  currentFrame.set("canvas");
});

test("a share the relay ends closes the capture, a new one starts, and what we watch goes on", async () => {
  await startSharing();
  for (const reason of [
    "screen sharing was switched off in this channel",
    "you can only listen in this channel now",
    "you cannot share your screen on this server for now",
  ]) {
    toPage("screenshare-error", { reason });
    await settle();
    assert.equal(captures.at(-1)!.track.stops, 1, `the browser still captures the screen: ${reason}`);
    assert.equal(get(isSharingScreen), false);
    assert.equal(kinds().includes("StopScreenShare"), false, "the relay ended it: nothing to tell it");
    await startSharing();
    assert.equal(share.sharing, true, "a new share starts");
  }
  assert.equal(get(watchingUserId), 7);
  assert.equal(get(currentFrame), "canvas");
});

test("an older relay's answer to a stop of nothing is no word about our share", async () => {
  await startSharing();
  for (const reason of ["not watching any screen share", "screen share not found", "not screen sharing"]) {
    toPage("screenshare-error", { reason });
  }
  await settle();
  assert.equal(get(isSharingScreen), true);
  assert.equal(share.sharing, true);
  assert.equal(captures[0].track.stops, 0);
  assert.deepEqual(toasts(), [], "and says nothing");
});

test("the browser's own Stop sharing ends our share only", async () => {
  await startSharing();
  captures[0].track.endedByTheBrowser();
  await settle();
  assert.deepEqual(kinds(), ["StartScreenShare", "StopScreenShare"]);
  assert.equal(get(isSharingScreen), false);
  assert.equal(share.sharing, false);
  assert.equal(get(watchingUserId), 7, "the share we watch stays on screen");
  assert.equal(get(currentFrame), "canvas");
  assert.equal(toasts().length, 1, "said once, as the desktop app says it");
});

test("a capture that ends while the encoder is probed is no share", async () => {
  world.probe = async () => {
    captures[0].track.endedByTheBrowser();
    return { codec: "H264", webCodec: "avc1.42E01F" };
  };
  await assert.rejects(share.start(720, 30), /cancelled/);
  assert.deepEqual(kinds(), []);
  assert.equal(share.sharing, false);
});

test("a share whose sound cannot be encoded goes on with its picture", async () => {
  await startSharing();
  (globalThis as any).AudioEncoder = class {
    state = "unconfigured";
    configure() {
      throw new Error("bitrateMode constant is not supported");
    }
  };
  const sound = new ScreenAudio({ ctx: { emit: toPage } } as any) as any;
  assert.equal(sound.ensureScreenEncoder(), null);
  await settle();
  assert.equal(get(isSharingScreen), true);
  assert.equal(share.sharing, true);
  assert.equal(invoked().some(([c]: [string]) => c === "stop_screen_capture"), false);
  assert.deepEqual(toasts(), ["Your share goes out without its sound."]);
  // Said once, off on the note button, and the next frame builds no new encoder
  assert.equal(get(screenAudioEnabled), false);
  assert.equal(sound.ensureScreenEncoder(), null);
  assert.equal(toasts().length, 1);
  // The note button's next press tries it again rather than switching off what is off already
  const engine = (await import("./audio.ts")).audio as unknown as { screenAudio: { failed?: boolean } };
  engine.screenAudio.failed = true;
  assert.equal(share.toggleAudio(), true);
  engine.screenAudio.failed = false;
  assert.equal(share.toggleAudio(), false);
});

test("closing the browser's picker is no error, a block by the system is", async () => {
  const { failureOf } = await import("../../lib/failure-rules.ts");
  const refuse = (message: string) =>
    Object.defineProperty(navigator, "mediaDevices", {
      value: { getDisplayMedia: () => Promise.reject(new DOMException(message, "NotAllowedError")) },
      configurable: true,
    });
  const refused = () => share.start(720, 30).then(() => assert.fail("it started"), failureOf);
  refuse("Permission denied by user");
  assert.equal((await refused()).code, "cancelled");
  refuse("Permission denied by system");
  assert.match((await refused()).text, /privacy settings/);
  assert.equal(share.sharing, false);
});
