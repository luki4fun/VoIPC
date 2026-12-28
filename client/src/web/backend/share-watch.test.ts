// Watching a share in the browser (share-watch.ts): what is watched changes when the relay
// confirms it, never when it is asked. A refused watch, a refused room join, a Stop pressed while
// the ask is out: each leaves the watch as the relay has it. The viewer and the edge's link are
// stand-ins that write down what they were told.

import { beforeEach, test } from "node:test";
import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { readFileSync } from "node:fs";

await import("../../lib/stores/node-stores.mjs");
/** What the viewer was told, how many edge links closed, how often our own share was stopped,
 *  and the connection under test. */
const world = { viewer: [] as string[], closed: 0, shareStops: 0, session: null as any };
Object.assign(globalThis, { __world: world });
const STAND_INS: Record<string, string> = {
  "wasm.ts": "export const wasm = () => ({});",
  "session.ts": "export {};",
  "sessions.ts": "export const sessionFor = () => globalThis.__world.session;",
  "page.ts": "export const setMetered = () => {};",
  "audio.ts": "export const audio = { mixer: {}, closeForLeave: async () => {} };",
  "call.ts": `
    export let voiceOwner = null;
    export const setOwner = (s) => { voiceOwner = s; };
    export const voiceSession = () => voiceOwner;
    export const standsIn = (s, c) => c !== 0 && s.channelId === c;`,
  "transport.ts": "export const openEdgeView = async () => ({ close: () => { globalThis.__world.closed++; } });",
  "share.ts": 'export const share = { stop: () => { globalThis.__world.shareStops++; } };',
  "video.ts": `
    const told = (line) => { globalThis.__world.viewer.push(line); };
    export const video = {
      startWatching: async (id) => told("start " + id),
      stopWatching: () => told("stop"),
      getStats: () => ({ frames_recv: 0 }),
      onVideoPacket() {},
    };`,
};
registerHooks({
  load(url, context, next) {
    const source = STAND_INS[/\/web\/backend\/([a-z-]+\.ts)$/.exec(url)?.[1] ?? ""];
    return source === undefined ? next(url, context) : { format: "module", source, shortCircuit: true };
  },
});
const { ShareWatch } = await import("./share-watch.ts");
const { channelsCommands } = await import("./commands/channels.ts");
const call = (await import("./call.ts")) as any;

const [ANN, BEN] = [7, 9];
const ROOM = 5;
const EDGE = { host: "edge.example", port: 9987, cert_hashes: [new Uint8Array(32)], ticket: new Uint8Array(8) };

/** A connection in a voice room, what it sent, and what it told the page. */
function inRoom() {
  const sent: any[] = [];
  const told: string[] = [];
  const s: any = {
    channelId: ROOM,
    roster: { isTextChannel: () => false },
    camera: { stop() {} },
    askVoice() {},
    carriesVoice: () => true,
    sendControl: (m: unknown) => void sent.push(m),
    emit: (name: string, p?: any) => void told.push(p?.sharer_user_id ? `${name} ${p.sharer_user_id}` : name),
  };
  const watch = (s.watch = new ShareWatch(s));
  world.session = s;
  call.setOwner(s);
  const stops = () => sent.filter((m) => m === "StopWatchingScreenShare").length;
  /** The relay's word that it sends us this share. */
  const confirmed = (id: number) => watch.handleWatchingScreenShare({ sharer_user_id: id, codec: "H264" });
  return { s, watch, sent, told, stops, confirmed };
}

const settle = () => new Promise((r) => setTimeout(r, 0));

beforeEach(() => {
  world.viewer.length = 0;
  world.closed = 0;
  world.shareStops = 0;
});

test("a refused watch leaves the share watched before as it is, its edge too", async () => {
  const { watch, told, stops, confirmed } = inRoom();
  watch.watchScreenShare(ANN);
  confirmed(ANN);
  watch.onWatchAt(ANN, 1, EDGE);
  await settle();
  // The relay refuses ben's (full, or just ended) and goes on sending ann's
  watch.watchScreenShare(BEN);
  assert.equal(world.closed, 0, "ann's frames still come over the edge");
  // The relay moves us back off the edge: a word about the share we watch
  watch.onWatchAt(ANN, 2, null);
  assert.equal(world.closed, 1, "ann's is still the share watched");
  assert.deepEqual(told.filter((l) => !l.startsWith("edge-view")), ["watching-screenshare 7"]);
  watch.stopWatchingScreenShare();
  assert.equal(stops(), 1);
  assert.deepEqual(world.viewer, ["start 7", "stop"]);
});

test("a refused watch with none before is nothing to stop", () => {
  const { watch, sent } = inRoom();
  watch.watchScreenShare(BEN);
  watch.stopWatchingScreenShare();
  assert.deepEqual(sent.slice(1), [], "a stop of nothing would come back as an error from a relay before 1.18.0-rc.3");
});

test("a Stop while the ask is out stops that watch once the relay confirms it", () => {
  const { watch, told, stops, confirmed } = inRoom();
  watch.watchScreenShare(BEN);
  watch.stopWatchingScreenShare();
  confirmed(BEN);
  assert.equal(stops(), 1, "the relay is told");
  assert.deepEqual(told, [], "and nothing is shown");
  assert.deepEqual(world.viewer.filter((l) => l.startsWith("start")), []);
  // Asked again, it is watched
  watch.watchScreenShare(BEN);
  confirmed(BEN);
  assert.deepEqual(told, ["watching-screenshare 9"]);
});

test("a share that ended by itself is not stopped again", () => {
  const { watch, stops, confirmed } = inRoom();
  watch.watchScreenShare(ANN);
  confirmed(ANN);
  watch.handleStoppedWatchingScreenShare({ reason: "sharer_stopped" });
  // The pop-out closing itself, or a move to another room
  watch.stopWatchingScreenShare();
  watch.forceStop();
  assert.equal(stops(), 0);
});

test("a refused room join leaves the share watched as it is; the leave ends it at once", async () => {
  const { watch, stops, confirmed } = inRoom();
  watch.watchScreenShare(ANN);
  confirmed(ANN);
  // A wrong password, a full room, an invite to a room that is gone: the relay leaves us here
  await channelsCommands.join_channel({ server: "relay", channelId: 6, password: "wrong" });
  channelsCommands.accept_invite({ server: "relay", channelId: 6 });
  watch.stopWatchingScreenShare();
  assert.equal(stops(), 1, "Stop watching still reaches the relay");
  assert.equal(world.shareStops, 0, "and our own share goes on");

  watch.watchScreenShare(ANN);
  confirmed(ANN);
  watch.onWatchAt(ANN, 1, EDGE);
  await settle();
  await channelsCommands.join_channel({ server: "relay", channelId: 0, password: null });
  assert.equal(world.closed, 1, "leaving the call ends it before the relay's answer");
  assert.equal(world.viewer.at(-1), "stop");
  assert.equal(world.shareStops, 1, "and our own share");
});

test("a move to another room ends the watch, and an ask still out", () => {
  const { watch, told, stops, confirmed } = inRoom();
  watch.watchScreenShare(ANN);
  confirmed(ANN);
  watch.watchScreenShare(BEN);
  watch.forceStop();
  assert.deepEqual(told, ["watching-screenshare 7", "screen-share-force-stopped"]);
  confirmed(BEN);
  assert.equal(stops(), 2, "a confirmation behind the move is stopped");
  assert.deepEqual(told, ["watching-screenshare 7", "screen-share-force-stopped"]);
});

test("only the watched share's packets are taken, from the relay's word to the end of the watch", () => {
  const { watch, confirmed } = inRoom();
  const from = (id: number) => Uint8Array.of(0x13, 0, 0, 0, id, 1, 2, 3);
  const taken = () => [ANN, BEN, 0].filter((id) => watch.takes(from(id)));
  assert.deepEqual(taken(), []);
  watch.watchScreenShare(ANN);
  confirmed(ANN);
  assert.deepEqual(taken(), [ANN]);
  watch.watchScreenShare(BEN);
  assert.deepEqual(taken(), [ANN], "ben's only once the relay sends it");
  confirmed(BEN);
  assert.deepEqual(taken(), [BEN]);
  assert.equal(watch.takes(Uint8Array.of(0x13, 0, 0)), false, "cut short");
  watch.stopWatchingScreenShare();
  assert.deepEqual(taken(), []);
});

// Where the packets come in: neither the viewer nor the mixer looks at who sent one.
test("a share's picture and sound pass that rule on their way in", () => {
  const session = readFileSync(new URL("./session.ts", import.meta.url), "utf8");
  assert.match(session, /if \(this\.watch\.takes\(bytes\)\) video\.onVideoPacket\(bytes\)/);
  assert.match(session, /this === voiceOwner && this\.watch\.takes\(bytes\)\) audio\.mixer\.onScreenAudioPacket\(bytes\)/);
  assert.equal(session.match(/onScreenAudioPacket\(|video\.onVideoPacket\(/g)?.length, 2, "no other way in");
});

// `Authenticated` and `GroupKeys` are said once: again they would name us anew, and start the
// group key over without the floors this page handed it at the first.
test("a second sign-in or start of the group key in one connection changes nothing", () => {
  const src = (f: string) => readFileSync(new URL(f, import.meta.url), "utf8");
  assert.match(src("./session.ts"), /if \(tag === "Authenticated" && this\.signedIn\) return;\s+this\.gk\.heard\(tag/);
  assert.match(src("./gk.ts"), /handleGroupKeys\(b: Body\): void \{[^}]*?if \(this\.begun\) return;\s+this\.begun = true;[^]*?keptGk\.take/);
});
