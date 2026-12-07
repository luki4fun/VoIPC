// Headless end-to-end self-test for the web client, driven by test-web.sh.
// Loaded instead of the UI when the page URL carries ?selftest=1. It exercises
// the same invoke()/listen() surface the Svelte components use and reports
// through console.log lines prefixed with "SELFTEST", which the driver parses.
//
// Query parameters:
//   name=<username>      required
//   channel=<name>       channel to create or join (default "e2e"); an invite
//                        fragment (#channel=<name>) takes precedence
//   textchannel=<name>   a text channel alongside the voice one: the talker
//                        creates it and writes in it while alone, the listener
//                        joins it late — after the two already hold a pairwise
//                        session, which is the case where a sender key used to
//                        go missing and every message read as undecryptable
//   role=talker|listener talker transmits a PTT burst, listener reports stats
//   talk_ms=<ms>         how long the talker's burst lasts (default 4000)
//   dm=<username>        send a direct message to this user once seen
//   duration=<ms>        main phase before the wrap-up (default 15000)
//   admin=<token>        wrap-up: log in as admin and kick the user in `kick`
//   kick=<username>      the user the admin kicks
//   expect_kick=1        wrap-up: wait (up to 10 s) to be kicked
//   expect_file=1        wrap-up: wait (up to 20 s) for the talker's file offer and fetch it
//   share=1              share a screen (a synthetic canvas stands in for the
//                        display, so headless browsers need no real capture)
//   watch=1              watch the first peer that starts sharing
//   share_res=480|720|1080, share_fps=15|30|60, share_noise=<blocks>
//                        what the share sends (default 480p at 15 fps, and that many
//                        random blocks a frame to cost bitrate, default 0); both sides log
//                        a share-window line every 10 s (the sharer's kbps, the
//                        viewer's canvas draws) for the capped-link lane; the
//                        sharer logs its quality ladder's changes (share-ladder), and
//                        the viewer its voice counters as they move (voice-tick)
//   trace=1              log what share-trace.ts kept at the end (trace-* lines): the
//                        sharer's frames as they went to the link, voice packets out
//                        and in, and the main thread's late moments (capped-link lane);
//                        and the viewer's drawn pictures with their share-clock stamps
//                        (trace-draws), its freeze and lag limits (lane-share-view.mjs)
//   proximity=off|2d|3d  proximity mode for a channel this run creates
//   pos=<x,y,z>          stand here (metres) and share the position with the
//                        channel, so peers receive a position beacon
//   spatialtest=2d|3d    run the settings panel's spatial test (a synthetic
//                        voice orbiting the listener) through the real mixer
//   file=<KiB>           while talking, send the `dm` peer a file of that size
//                        (1 MiB of text, which deflates, then random bytes);
//                        the peer fetches it and checks it byte for byte. Both
//                        report the main thread's long tasks meanwhile.
//   bench=1              the voice bench (tools/voice-bench/live-browser.sh, selftest-bench.ts):
//                        no lane or mic effects, the talker's sent audio and the listener's
//                        mixer output recorded for the driver, each side's loop ending with
//                        the talk; bench_apm=0 asks the talker's getUserMedia for no AEC/NS/AGC
//   sharebench=1         the share bench (tools/share-bench/lane_browser.sh, selftest-share-bench.ts):
//                        the share shows a scene (scene=<webm url>, scene_w/h/fps, scene_audio=<wav
//                        url>) instead of the synthetic canvas, the sharer logs each frame's number
//                        and capture time, the viewer each drawn frame's (probe=0: time only), both
//                        record the share's sound; pic_every=N keeps every Nth frame as a PNG;
//                        watch_delay_ms=<ms> watches that long after the share started (late
//                        viewer); talk=0 keeps the talker silent (sound runs); no voice effects
//   camera=1, watch_camera=1  the camera lane (selftest-camera.ts): send a camera, or watch one

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { parseInviteFragment } from "../lib/invite";
import { checkGoldenValues, testLabel, type ProximityMode } from "../lib/spatial";
import { share, type ShareSender } from "./backend/share";
import { viewStats } from "../lib/share-view-stats";
import type { ShareStats } from "../lib/share-stats";
import {
  traceDraws,
  traceFrames,
  traceLag,
  traceLagStart,
  traceShareClock,
  traceShareHeard,
  traceVoiceIn,
  traceVoiceOut,
  traceWrites,
} from "./backend/share-trace";
import { installBench } from "./selftest-bench";
import { installShareBench } from "./selftest-share-bench";
import { CAMERA_EVENTS, installCamera } from "./selftest-camera";

interface ChannelInfo { channel_id: number; name: string; text?: boolean }
interface UserInfo { user_id: number; username: string; channel_id: number; is_screen_sharing?: boolean }

/**
 * Stand-in for a display: an animated canvas as a MediaStream. Headless
 * browsers have no screen to capture and no picker to click, so the sharer role
 * replaces getDisplayMedia with this. Product code is untouched — the override
 * lives on the navigator.mediaDevices instance and shadows the prototype method.
 */
function fakeDisplayCapture(fps: number, height: number, noise: number): void {
  const canvas = document.createElement("canvas");
  canvas.width = ({ 480: 854, 720: 1280, 1080: 1920 } as Record<number, number>)[height] ?? 854;
  canvas.height = height;
  const ctx = canvas.getContext("2d")!;
  let frame = 0;
  setInterval(() => {
    frame++;
    // Moving content: a static image would encode to almost nothing and hide
    // a broken pipeline behind a plausible byte count.
    ctx.fillStyle = `hsl(${(frame * 7) % 360}, 70%, 45%)`;
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    ctx.fillStyle = "#fff";
    ctx.fillRect((frame * 13) % canvas.width, 120, 160, 160);
    ctx.font = "48px sans-serif";
    ctx.fillText(`frame ${frame}`, 40, 400);
    // The capped-link lane: blocks that change every frame, so the encoder needs about its
    // target bitrate and the link is what gives way
    if (noise > 0) {
      for (let i = 0; i < noise; i++) {
        ctx.fillStyle = `hsl(${(Math.random() * 360) | 0}, 80%, ${(30 + Math.random() * 40) | 0}%)`;
        ctx.fillRect((Math.random() * canvas.width) | 0, (Math.random() * canvas.height) | 0, 24, 24);
      }
    }
  }, Math.round(1000 / fps));
  const stream = canvas.captureStream(fps);
  navigator.mediaDevices.getDisplayMedia = async () => stream;
}

// Wall clock, not a page-relative one: the two sides run in separate browsers
// and the only interesting question about a failed run is the order of events
// *between* them ("did alice send before bob asked?"). The suffix goes last so
// the checks in test-web.sh, which match on the message and its payload, are
// unaffected — as is Firefox's `", source: …"` tail, stripped by the same sed.
function log(line: string, data?: unknown) {
  console.log(
    `SELFTEST ${line}${data === undefined ? "" : " " + JSON.stringify(data, (_k, v) => (typeof v === "bigint" ? Number(v) : v))} @${Date.now()}`,
  );
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** How long after the listener is seated the talker's schedule starts (see its loop): with this
 *  loop's tick, 4.3-4.5 s, where every lane ran before the clock (3.6-5.8 s, soak 45226171956).
 *  6 s put her file offer within 0.4 s of the end of his 15 s, and once past it (soak 45269825608). */
const TALKER_LAG_MS = 4000;

async function sha256(bytes: Uint8Array): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes as Uint8Array<ArrayBuffer>));
  return Array.from(digest, (b) => b.toString(16).padStart(2, "0")).join("");
}

export async function run(params: URLSearchParams): Promise<void> {
  const name = params.get("name") ?? `web${Math.floor(Math.random() * 1000)}`;
  const invite = parseInviteFragment(window.location.hash);
  const channelName = invite?.channel ?? params.get("channel") ?? "e2e";
  const role = params.get("role") ?? "listener";
  const dmTarget = params.get("dm");
  const duration = Number(params.get("duration") ?? 15000);
  const adminToken = params.get("admin");
  const kickTarget = params.get("kick");
  const expectKick = params.has("expect_kick");
  const doShare = params.has("share");
  const doWatch = params.has("watch");
  const shareRes = Number(params.get("share_res") ?? 480);
  const shareFps = Number(params.get("share_fps") ?? 15);
  const shareNoise = Number(params.get("share_noise") ?? 0);
  const textChannelName = params.get("textchannel");
  const proximity = (params.get("proximity") ?? "off") as ProximityMode;
  const ownPosition = params.get("pos");
  const spatialTest = params.get("spatialtest") as "2d" | "3d" | null;
  const fileKib = Number(params.get("file") ?? 0);
  const expectFile = params.has("expect_file");
  const talkMs = Number(params.get("talk_ms") ?? 4000);
  const trace = params.get("trace") === "1";
  // The server id every server-scoped command names: the address we connect with
  const server = window.location.host;

  // The spatial formula is written twice (Rust for the native mixer, TypeScript
  // for the worklet). This proves the browser copy still matches the table both
  // sides assert, so the two cannot drift apart unnoticed.
  const spatialMismatch = checkGoldenValues();
  log(spatialMismatch === null ? "spatial ok" : "spatial mismatch", spatialMismatch ?? undefined);

  window.addEventListener("error", (e) => log("error", { message: e.message }));
  // test-web.sh hides a keyholder's page through DevTools: when it was hidden and shown again,
  // and once a timer of its own came a second or more late, as a hidden page's are clamped
  // (after a grace, and not while it plays sound): from then on its duty runs under the clamp
  let hiddenRun = 0;
  document.addEventListener("visibilitychange", () => {
    log("page-visibility", { state: document.visibilityState });
    if (document.visibilityState !== "hidden") return;
    const run = ++hiddenRun;
    const hiddenAt = performance.now();
    let last = hiddenAt;
    const look = () => {
      if (run !== hiddenRun || document.visibilityState !== "hidden") return;
      const now = performance.now();
      if (now - last >= 900) {
        log("page-timers-clamped", { late_ms: Math.round(now - last - 50), hidden_ms: Math.round(now - hiddenAt) });
        return;
      }
      last = now;
      setTimeout(look, 50);
    };
    setTimeout(look, 50);
  });
  window.addEventListener("unhandledrejection", (e) => log("error", { message: String(e.reason) }));

  let channels: ChannelInfo[] = [];
  const users = new Map<number, UserInfo>();
  let myUserId = 0;
  let joinedChannelId = 0;
  let dmSent = false;
  let chatSent = false;
  let earlySent = false;
  let isAdmin = false;
  let kicked = false;
  let sharing = false;
  let watching = false;
  let sharerUserId = 0;
  let framesDrawn = 0;
  /** Pictures the viewer drew on our canvas (the frame event comes once). */
  let canvasDraws = 0;
  /** The frame rate the viewer's stats show (share-view-stats.ts, row 6.1), read every 500 ms
   *  as the pill reads it: summed per 10 s window and over the whole watch. */
  const shown = { sum: 0, n: 0, allSum: 0, allN: 0 };
  /** Every 10 s while sharing or watching: what went out, or what was drawn, in that window. */
  let shareWindows: ReturnType<typeof setInterval> | null = null;
  const startShareWindows = () => {
    if (shareWindows !== null) return;
    let lastBytes = 0;
    let lastDraws = 0;
    let lastRecv = 0;
    setInterval(() => {
      if (!watching) return;
      const fps = viewStats.read().fps;
      shown.sum += fps;
      shown.n++;
      shown.allSum += fps;
      shown.allN++;
    }, 500);
    shareWindows = setInterval(() => {
      invoke<ShareStats>("get_screen_share_stats")
        .then((st) => {
          const kbps = Math.round(((st.bytes_sent - lastBytes) * 8) / 10_000);
          lastBytes = st.bytes_sent;
          log("share-window", {
            frames_sent: st.frames_sent,
            kbps,
            drawn: canvasDraws - lastDraws,
            came: st.frames_recv - lastRecv,
            shown_fps: shown.n > 0 ? Math.round((shown.sum / shown.n) * 10) / 10 : null,
          });
          lastDraws = canvasDraws;
          lastRecv = st.frames_recv;
          shown.sum = shown.n = 0;
        })
        .catch(() => {});
    }, 10_000);
  };
  let textChannelId = 0;
  let textCreated = false;
  let textJoined = false;
  let textEarlySent = false;
  let textChatSent = false;
  /** When someone else was first seen in the text channel. */
  let textPeerSeen = 0;
  /** Who else is in the text channel, so the talker writes once somebody reads. */
  const textPeers = new Set<number>();
  /** When the relay said someone else took a seat in our room (wall clock, from the event). */
  let peerSeatedAt = 0;
  // What App.svelte would hand to a newcomer, per channel: a member of several
  // channels must answer each one with its own conversation.
  type SeenMessage = { user_id: number; username: string; content: string; timestamp: number };
  const histories = new Map<number, SeenMessage[]>();
  const historyOf = (channelId: number): SeenMessage[] => {
    const list = histories.get(channelId);
    if (list) return list;
    const fresh: SeenMessage[] = [];
    histories.set(channelId, fresh);
    return fresh;
  };

  // A file sent or fetched while voice runs: how long it took, and how long
  // the main thread was busy meanwhile (voice is built and sent there)
  const longTasks: { start: number; ms: number }[] = [];
  try {
    new PerformanceObserver((list) => {
      for (const t of list.getEntries()) longTasks.push({ start: t.startTime, ms: t.duration });
    }).observe({ type: "longtask", buffered: true });
  } catch {
    // no long-task timing in this engine (Firefox): nothing to report
  }
  // Set in the closures below, so a plain `= null` would read as always null
  let fileWindow = null as [number, number] | null;
  /** The file this side sends or fetches, which the wrap-up waits for: in a
   *  call a transfer yields to voice, and may outlast the main phase. */
  let fileTransfer = null as Promise<void> | null;
  async function sendOffered(to: number): Promise<void> {
    const t0 = performance.now();
    try {
      const bytes = new Uint8Array(fileKib * 1024);
      const text = new TextEncoder().encode("a line of the self-test's log file, again\n".repeat(25_600));
      bytes.set(text.subarray(0, Math.min(text.length, bytes.length)));
      for (let i = text.length; i < bytes.length; i += 65_536) {
        crypto.getRandomValues(bytes.subarray(i, Math.min(i + 65_536, bytes.length)));
      }
      const sha = await sha256(bytes);
      const file = await invoke("send_file", bytes, {
        headers: { "x-voipc-file": JSON.stringify({ server, conv: { direct: to }, compress: true, op: "selftest" }) },
      });
      fileWindow = [t0, performance.now()];
      log("file-sent", { bytes: bytes.length, ms: Math.round(performance.now() - t0) });
      await invoke("send_direct_message", { server, targetUserId: to, content: `file:${JSON.stringify({ file, sha })}` });
    } catch (e) {
      log("error", { message: `file send: ${String(e)}` });
    }
  }
  async function fetchOffered(from: number, offer: string): Promise<void> {
    const t0 = performance.now();
    try {
      const { file, sha } = JSON.parse(offer);
      const got = await invoke<ArrayBuffer>("fetch_file", { server, conv: { direct: from }, file, op: "selftest" });
      const bytes = new Uint8Array(got);
      fileWindow = [t0, performance.now()];
      log("file-fetched", { ok: (await sha256(bytes)) === sha, bytes: bytes.length, ms: Math.round(performance.now() - t0) });
    } catch (e) {
      log("error", { message: `file fetch: ${String(e)}` });
    }
  }

  // The voice bench, before connect: it wraps the worklet nodes the app builds on joining
  const bench = params.get("bench") === "1" ? installBench(role, params, () => myUserId, log) : null;
  // The share bench, before connect too: the scene is loaded while nothing is connected
  const shareBench = params.get("sharebench") === "1" ? installShareBench(role, params, log) : null;
  // The camera lane (test-web.sh CAMERA=1)
  const camera = installCamera(params, log);
  const watchDelayMs = Number(params.get("watch_delay_ms") ?? 0);
  const mayTalk = params.get("talk") !== "0";
  /** When this side first knew a peer shares (the viewer's late-watch clock). */
  let sharerSeenAt = 0;
  if (shareBench) {
    try {
      await shareBench.prepare();
    } catch (e) {
      log("error", { message: `sharebench prepare: ${String(e)}` });
    }
  }

  const watched = [
    "channel-list", "user-list", "user-joined", "user-left", "media-key-installed",
    "media-key-missing", "user-speaking", "channel-chat-message", "direct-chat-message",
    "latency-update", "connection-lost", "channel-error", "audio-device-error",
    "identity-key-changed", "poke-received", "admin-status", "admin-error",
    "server-disconnected", "channel-history-requested", "channel-history-received", "channel-users",
    "screenshare-started", "screenshare-stopped", "watching-screenshare",
    "stopped-watching-screenshare", "screenshare-error", "screenshare-frame",
    "viewer-count-changed",
    // Where a share is watched from when the relay sends the viewer to a media edge
    // (protocol 26): test-web.sh's EDGE lane looks for "ready" and no "failed"
    "edge-view",
    "user-position", "proximity-mode", "channel-created", "channel-updated",
    // The group key's lines (stores/gk.ts `gkListeners`): who holds a channel's keys, a post
    // held or dropped, new readers, a new generation, a warning
    "gk-state", "gk-post-dropped", "gk-readers", "gk-keyholders", "gk-anew", "gk-warning",
    ...CAMERA_EVENTS,
  ];
  // Every other event comes as {server, data}; the lines below log and read
  // `data`, so what test-web.sh greps for is what it always was.
  const bare = new Set(["audio-device-error", "screenshare-frame"]);
  for (const ev of watched) {
    await listen(ev, (raw: { payload: unknown }) => {
      const e = { payload: bare.has(ev) ? raw.payload : (raw.payload as { data: unknown }).data };
      if (ev !== "latency-update") log(`event ${ev}`, e.payload);
      camera?.onEvent(ev, e.payload, myUserId);
      if (ev === "channel-list") channels = e.payload as ChannelInfo[];
      // The full list is sent once, at login; a channel made afterwards
      // arrives on its own, and the sidebar folds it in (App.svelte upsertById)
      if (ev === "channel-created" || ev === "channel-updated") {
        const ch = e.payload as ChannelInfo;
        channels = [...channels.filter((c) => c.channel_id !== ch.channel_id), ch];
      }
      // A text channel is a subscription, not a move: its roster says nothing
      // about where anybody stands, so it is kept apart from `users` — which
      // is what the voice checks below read to find their peer.
      const isTextChannel = (id: number) => channels.some((c) => c.channel_id === id && c.text);
      if (ev === "user-list") {
        const p = e.payload as { channel_id: number; users: UserInfo[] };
        if (isTextChannel(p.channel_id)) {
          if (p.channel_id === textChannelId) {
            for (const u of p.users) if (u.user_id !== myUserId) textPeers.add(u.user_id);
          }
        } else {
          for (const u of p.users) users.set(u.user_id, u);
        }
      }
      // Nobody is told who follows a text channel: the talker looks, in its loop below
      if (ev === "channel-users") {
        const p = e.payload as { channel_id: number; users: UserInfo[] };
        if (p.channel_id === textChannelId) {
          for (const u of p.users) if (u.user_id !== myUserId) textPeers.add(u.user_id);
        }
      }
      if (ev === "user-joined") {
        const u = e.payload as UserInfo;
        if (!isTextChannel(u.channel_id)) users.set(u.user_id, u);
        if (u.user_id !== myUserId && u.channel_id !== 0 && u.channel_id === joinedChannelId && peerSeatedAt === 0) {
          peerSeatedAt = Date.now();
        }
      }
      if (ev === "admin-status") {
        const p = e.payload as { user_id: number; is_admin: boolean };
        if (p.user_id === myUserId) isAdmin = p.is_admin;
      }
      if (ev === "server-disconnected") kicked = true;
      if (ev === "screenshare-started") {
        const p = e.payload as { user_id: number };
        if (p.user_id !== myUserId) {
          sharerUserId = p.user_id;
          if (sharerSeenAt === 0) sharerSeenAt = Date.now();
        }
      }
      if (ev === "screenshare-frame") framesDrawn++;
      if (ev === "direct-chat-message") {
        const m = e.payload as { from_user_id: number; content: string };
        if (m.from_user_id !== myUserId && m.content.startsWith("file:")) {
          fileTransfer = fetchOffered(m.from_user_id, m.content.slice(5));
        }
      }
      // What App.svelte does for a sharer: encode only while someone watches.
      // A viewer's keyframe request the session handles itself.
      if (ev === "viewer-count-changed") {
        const p = e.payload as { viewer_count: number };
        const cmd = p.viewer_count > 0 ? "start_screen_capture" : "stop_screen_capture";
        invoke(cmd, { resolution: shareRes, fps: shareFps }).catch((err) =>
          log("error", { message: `${cmd}: ${String(err)}` }),
        );
      }
      if (ev === "channel-chat-message") {
        const m = e.payload as SeenMessage & { channel_id: number; decryption_failed?: boolean };
        // What App.svelte files: ciphertext we could not open stays on screen
        // but is never offered to anybody as history.
        if (!m.decryption_failed) {
          historyOf(m.channel_id).push({
            user_id: m.user_id, username: m.username, content: m.content, timestamp: m.timestamp,
          });
        }
      }
      if (ev === "channel-history-requested") {
        // The UI's job in the real app: answer with that channel's recent chat
        const p = e.payload as { channel_id: number; from_user_id: number; sealed?: boolean };
        invoke("send_channel_history", {
          server,
          channelId: p.channel_id,
          targetUserId: p.from_user_id,
          messages: historyOf(p.channel_id).slice(-50),
          sealed: p.sealed ?? false,
        }).catch((err) => log("error", { message: `history: ${String(err)}` }));
      }
      if (ev === "user-left" && textChannelId !== 0) {
        const p = e.payload as { user_id: number; channel_id: number };
        if (p.channel_id === textChannelId) textPeers.delete(p.user_id);
      }
    });
  }

  try {
    // The hand-off these runs exercise takes the switch, which starts off
    await invoke("set_config_bool", { key: "share_channel_history", value: true });
    const userId = await invoke<number>("connect", {
      address: server,
      username: name,
      acceptInvalidCerts: false,
    });
    myUserId = userId;
    log("connected", { user_id: userId, name });
    // The spatial test plays a synthetic voice through the real mixer, so the
    // played-frame count below proves the whole path renders it
    if (spatialTest) {
      try {
        await invoke("start_spatial_test", { mode: spatialTest });
        log("spatial-test-started", { mode: spatialTest, where: testLabel(spatialTest, 0) });
      } catch (e) {
        log("error", { message: `spatial test: ${String(e)}` });
      }
    }
  } catch (e) {
    log("connect-failed", { error: String(e) });
    log("done");
    return;
  }

  // Wait for the channel list, then create or join the test channel
  for (let i = 0; i < 50 && channels.length === 0; i++) await sleep(100);
  const existing = channels.find((c) => c.name === channelName);
  try {
    if (existing) {
      await invoke("join_channel", { server, channelId: existing.channel_id, password: invite?.password ?? null });
      joinedChannelId = existing.channel_id;
    } else {
      await invoke("create_channel", { server, name: channelName, password: null, proximity });
    }
    log("channel-requested", { channel: channelName, existing: !!existing, source: invite ? "invite" : "param" });
  } catch (e) {
    log("error", { message: `channel: ${String(e)}` });
  }

  // The talker's text channel, made before the loop so its first message is
  // written while nobody else is in it — which is what the listener later has
  // to be handed as history. And made before early-chat-sent below, which is
  // the line test-web.sh starts bob on and hides alice's page after: made
  // after it, the retries below ran on a hidden page, whose timers Chrome
  // stretched until the channel took 16-18 s on CI (run 45225396106), and bob
  // finished his whole run, or joined the channel before its first line was
  // written, while alice had not reached her loop yet.
  if (textChannelName && role === "talker") {
    try {
      textCreated = true;
      // Creating a channel is rate limited (one, then one per five seconds),
      // and this is the second one this client asks for — so the refusal comes
      // back as a channel-error and the channel simply never appears. Ask
      // again until it does.
      for (let attempt = 0; attempt < 8 && textChannelId === 0; attempt++) {
        await invoke("create_channel", {
          server,
          name: textChannelName, password: null, proximity: "off", anonymous: false, text: true,
        });
        for (let i = 0; i < 60 && textChannelId === 0; i++) {
          await sleep(50);
          textChannelId = channels.find((c) => c.name === textChannelName)?.channel_id ?? 0;
        }
      }
      log("text-channel-created", { channel: textChannelName, channel_id: textChannelId });
      if (textChannelId !== 0) {
        textEarlySent = true;
        const early = `text early from ${name}`;
        await invoke("send_channel_message", { server, content: early, channelId: textChannelId });
        const inHistory = () => historyOf(textChannelId).some((m) => m.content === early);
        for (let i = 0; i < 100 && !inHistory(); i++) await sleep(50);
        log("text-early-sent", { in_history: inHistory() });
      }
    } catch (e) {
      log("error", { message: `text channel: ${String(e)}` });
    }
  }

  // The message alice types while alone, sent before the loop rather than on
  // its first tick: a peer that joins in between asks for the channel history
  // straight away, and she can only hand over what she already has.
  if (role === "talker") {
    // No fixed budget: test-web.sh holds the second browser until the line
    // below appears, so taking longer here costs time but never correctness.
    for (let i = 0; i < 200 && joinedChannelId === 0; i++) {
      await sleep(50);
      const me = users.get(myUserId);
      if (me && me.channel_id !== 0) joinedChannelId = me.channel_id;
    }
    if (joinedChannelId === 0) {
      log("error", { message: "no channel after 10s, skipping the early message" });
    } else {
      earlySent = true;
      const early = `early from ${name}`;
      const inHistory = () => historyOf(joinedChannelId).some((m) => m.content === early);
      try {
        await invoke("send_channel_message", { server, content: early });
        // "Sent" is not the state the next peer depends on: the message reaches
        // channelHistory — the list handed to a newcomer — only when the server
        // echoes it back. Log the line the harness waits for once it is there.
        for (let i = 0; i < 100 && !inHistory(); i++) await sleep(50);
        log("early-chat-sent", { in_history: inHistory() });
      } catch (e) {
        log("error", { message: `early chat: ${String(e)}` });
      }
    }
  }

  // The talker's clock is set again once the listener is seated (below)
  let started = Date.now();
  let clockSet = false;
  let talked = false;
  let positionShared = false;
  let effectsSet = false;
  let voiceSeen = [0, 0];
  while (Date.now() - started < duration) {
    await sleep(500);
    // The viewer's voice counters as they move: the capped-link lane counts loss per window
    if (role === "listener" && doWatch) {
      const [played, lost] = await invoke<[number, number]>("get_voice_stats").catch(() => [0, 0]);
      if (played !== voiceSeen[0] || lost !== voiceSeen[1]) {
        voiceSeen = [played, lost];
        log("voice-tick", { played, lost });
      }
    }
    const me = users.get(myUserId);
    if (me && me.channel_id !== 0) joinedChannelId = me.channel_id;

    // The listener joins the text channel late, and on purpose: by now the two
    // hold a pairwise Signal session from the voice channel, which is exactly
    // the case where the group key used to go missing — the other side thought
    // it had already handed one over, and every message read as undecryptable.
    if (textChannelName && !textCreated && !textJoined && Date.now() - started > 6000) {
      const listed = channels.find((c) => c.name === textChannelName);
      if (listed) {
        textJoined = true;
        textChannelId = listed.channel_id;
        try {
          await invoke("join_channel", { server, channelId: textChannelId, password: null });
          log("text-channel-joined", { channel: textChannelName, channel_id: textChannelId });
          // What the first opening of a channel does in the app: nothing asks by itself
          const others = [...users.keys()].filter((id) => id !== myUserId);
          await invoke("request_channel_history", { server, channelId: textChannelId, targetUserIds: others });
        } catch (e) {
          log("error", { message: `text join: ${String(e)}` });
        }
      }
    }

    // Both sides write once the other is in there, which is what proves the
    // key exchange worked in both directions.
    if (textChannelId !== 0 && textPeers.size === 0) {
      invoke("request_channel_users", { server, channelId: textChannelId }).catch((err) =>
        log("error", { message: `text users: ${String(err)}` }),
      );
    }
    // A writer asks who came at most every two seconds, and someone who came since gets
    // the post after: past that, as nobody on a screen hurries.
    if (textPeers.size > 0 && textPeerSeen === 0) textPeerSeen = Date.now();
    if (textChannelId !== 0 && !textChatSent && textPeerSeen !== 0 && Date.now() - textPeerSeen > 2500) {
      textChatSent = true;
      try {
        await invoke("send_channel_message", {
          server,
          content: `text hello from ${name}`,
          channelId: textChannelId,
        });
        log("text-chat-sent", { peers: textPeers.size });
      } catch (e) {
        log("error", { message: `text chat: ${String(e)}` });
      }
    }
    // The listener writes its own first line there too, so the talker's copy
    // of the newcomer's key is covered by the same run.
    if (textChannelId !== 0 && textJoined && !textEarlySent && Date.now() - started > 7000) {
      textEarlySent = true;
      try {
        await invoke("send_channel_message", {
          server,
          content: `text first from ${name}`,
          channelId: textChannelId,
        });
        log("text-first-sent");
      } catch (e) {
        log("error", { message: `text first: ${String(e)}` });
      }
    }

    // Proximity chat: stand somewhere and share it, so the peer's client
    // receives a position beacon and places us. Once the relay has seated us
    // (our own row in the room's list): a joiner's joinedChannelId is set when
    // it asks, and a share before the seat throws and is never tried again.
    // The lossy lane's seat once took 776 ms against this loop's 500 ms tick.
    if (ownPosition && !positionShared && joinedChannelId !== 0 && users.get(myUserId)?.channel_id === joinedChannelId) {
      positionShared = true;
      const [x, y, z] = ownPosition.split(",").map(Number);
      try {
        await invoke("set_own_position", { pos: [x, y, z] });
        await invoke("set_position_sync", { enabled: true });
        log("position-shared", { x, y, z });
      } catch (e) {
        log("error", { message: `position: ${String(e)}` });
      }
    }
    const peers = [...users.values()].filter((u) => u.user_id !== myUserId && u.channel_id === joinedChannelId && joinedChannelId !== 0);

    // The talker's schedule (share at 3 s, chat at 4, talk at 5, the end at
    // `duration`) runs from TALKER_LAG_MS after the listener took his seat, so
    // by then he holds the room's key and has joined the text channel, however
    // late his browser came up. Every lane was tuned on that shape, when the
    // text channel's 6 s creation sat between his start and her loop; once
    // that moved before it, a late bob (the lossy lane 3-8 s, the capped one
    // 10-14 s) would have met a talker already half done. His own main phase
    // still ends `duration` after his start, so the lag is what her share,
    // talk and file have of it.
    // The seat's time comes from the event, not this loop's tick, which a
    // hidden page's timers stretch.
    if (role === "talker" && !clockSet && peers.length > 0) {
      clockSet = true;
      const seatedAt = peerSeatedAt || Date.now();
      started = seatedAt + TALKER_LAG_MS;
      log("talker-clock", { seated_ms_ago: Date.now() - seatedAt, lag_ms: TALKER_LAG_MS });
    }

    // Drive both kinds of lane — one coming in, and our own going out — with
    // all four controls on, so the voice checks below cover the whole chain:
    // an exception anywhere in the worklet's mix stops the stats message this
    // run asserts on. Deliberately not its own check line — one that cannot
    // fail is worse than none.
    if (!effectsSet && peers.length > 0 && !bench && !shareBench) {
      effectsSet = true;
      try {
        await invoke("set_user_fx", {
          userId: peers[0].user_id,
          effect: "radio",
          muffle: 4,
          reverb: 6,
          water: 3,
        });
        await invoke("set_mic_fx", { effect: "phone", muffle: 2, reverb: 5, water: 4 });
        log("effects-set", { peer: peers[0].user_id });
      } catch (e) {
        log("error", { message: `effects: ${String(e)}` });
      }
    }

    // A message typed while alone: queued until a peer arrives, and part of
    // the channel history handed to that peer
    if (role === "talker" && !earlySent && joinedChannelId !== 0) {
      earlySent = true;
      try {
        await invoke("send_channel_message", { server, content: `early from ${name}` });
        log("early-chat-sent");
      } catch (e) {
        log("error", { message: `early chat: ${String(e)}` });
      }
    }
    // Give the Signal handshake + sender-key exchange a moment, then chat once
    if (!chatSent && peers.length > 0 && Date.now() - started > 4000) {
      chatSent = true;
      try {
        await invoke("send_channel_message", { server, content: `hello from ${name}` });
        log("chat-sent");
      } catch (e) {
        log("error", { message: `chat: ${String(e)}` });
      }
    }
    if (!dmSent && dmTarget) {
      const target = [...users.values()].find((u) => u.username === dmTarget);
      if (target && Date.now() - started > 4000) {
        dmSent = true;
        try {
          await invoke("send_direct_message", { server, targetUserId: target.user_id, content: `dm from ${name}` });
          log("dm-sent", { to: target.user_id });
        } catch (e) {
          log("error", { message: `dm: ${String(e)}` });
        }
      }
    }
    if (doShare && !sharing && peers.length > 0 && Date.now() - started > 3000) {
      sharing = true;
      try {
        if (!shareBench) fakeDisplayCapture(shareFps, shareRes, shareNoise);
        await invoke("start_screen_share", {
          sourceType: "display",
          sourceId: "0",
          resolution: shareRes,
          fps: shareFps,
        });
        log("share-started", { resolution: shareRes, fps: shareFps });
        startShareWindows();
        if (trace) traceLagStart();
      } catch (e) {
        log("error", { message: `share: ${String(e)}` });
      }
    }
    // A peer's share shows up as ScreenShareStarted, or (for a late joiner) as
    // is_screen_sharing in the user list.
    if (doWatch && !watching && Date.now() - started > 4000) {
      const target =
        sharerUserId || peers.find((u) => u.is_screen_sharing)?.user_id || 0;
      if (target !== 0 && sharerSeenAt === 0) sharerSeenAt = Date.now();
      if (target !== 0 && Date.now() - sharerSeenAt >= watchDelayMs) {
        watching = true;
        try {
          // The viewer component's job: hand the canvas to the web backend
          const canvas = document.createElement("canvas");
          document.body.appendChild(canvas);
          // Every picture the viewer puts on it, counted (the frame event comes once)
          const g = canvas.getContext("2d", shareBench ? { willReadFrequently: true } : undefined)!;
          const draw = g.drawImage.bind(g) as (...a: unknown[]) => void;
          (g as unknown as { drawImage: (...a: unknown[]) => void }).drawImage = (...a: unknown[]) => {
            canvasDraws++;
            draw(...a);
          };
          shareBench?.watchCanvas(canvas, g);
          (window as any).__voipc_web?.setVideoCanvas(canvas);
          shareBench?.watchAsked();
          await invoke("watch_screen_share", { sharerUserId: target });
          log("watch-requested", { sharer: target });
          startShareWindows();
          if (trace) traceLagStart();
        } catch (e) {
          log("error", { message: `watch: ${String(e)}` });
        }
      }
    }
    await camera?.tick(Date.now() - started, peers.length);
    if (role === "talker" && mayTalk && !talked && peers.length > 0 && Date.now() - started > 5000) {
      talked = true;
      try {
        await invoke("start_transmit");
        log("transmit-started");
        // A file crosses while this side talks: what voice does then is the measure
        const fileTo = fileKib > 0 ? [...users.values()].find((u) => u.username === dmTarget) : undefined;
        if (fileTo) fileTransfer = sendOffered(fileTo.user_id);
        await sleep(talkMs);
        await invoke("stop_transmit");
        log("transmit-stopped");
      } catch (e) {
        log("error", { message: `transmit: ${String(e)}` });
      }
    }
    // The voice bench: the talker stays 3 s after her talk (its last packets are on their way),
    // the listener until that talk is over
    if (bench && role === "talker" && talked) {
      await sleep(3000);
      break;
    }
    if (bench?.listenerDone()) break;
  }
  if (bench) await bench.finish();
  if (shareBench) await shareBench.finish();

  // Everything this side can read in the text channel, named rather than
  // counted: a missing group key shows up here as the message that is absent.
  if (textChannelId !== 0) {
    log("text-channel-read", { messages: historyOf(textChannelId).map((m) => m.content) });
  }

  if (spatialTest) {
    log("spatial-test", { where: testLabel(spatialTest, (Date.now() - started) / 1000) });
    await invoke("stop_spatial_test").catch(() => {});
  }

  // The talker's file may still be on its way when this side's main phase ends: wait for its
  // offer, then for the fetch, rather than have the wrap-up's kick cut it (soak 45269825608)
  if (expectFile) for (let i = 0; i < 200 && !fileTransfer; i++) await sleep(100);
  if (fileTransfer) await Promise.race([fileTransfer, sleep(60_000)]);
  if (fileWindow) {
    const [from, to] = fileWindow;
    const during = longTasks.filter((t) => t.start + t.ms > from && t.start < to);
    log("file-longtasks", { count: during.length, max: Math.round(Math.max(0, ...during.map((t) => t.ms))) });
  }

  try {
    const [played, lost] = await invoke<[number, number]>("get_voice_stats");
    log("voice-stats", { played, lost });
    // The bundle ships the worklet's Opus decoder: falling back to WebCodecs
    // here means FEC and PLC are silently gone (H3-05)
    const decoder = await invoke<string>("get_voice_decoder");
    log("voice-decoder", { decoder });
    if (decoder !== "worklet") log("error", { message: `voice decoded by ${decoder}, not the worklet's Opus decoder` });
  } catch (e) {
    log("error", { message: `voice-stats: ${String(e)}` });
  }

  if (shareWindows !== null) clearInterval(shareWindows);
  // The capped-link lane's trace (share-trace.ts), in lines of 200 rows
  if (trace) {
    const dump = (what: string, rows: number[][]) => {
      for (let i = 0; i < rows.length; i += 200) log(`trace-${what}`, rows.slice(i, i + 200));
    };
    dump("frames", traceFrames);
    dump("writes", traceWrites);
    dump("voice-out", traceVoiceOut);
    dump("voice-in", traceVoiceIn);
    dump("lag", traceLag);
    // Kept by the viewer (video.ts), from the stamp its feeder gave the sink: the sink's
    // decoder sees its own chunk count (video-sink.ts), not the share clock
    dump("draws", traceDraws);
    dump("share-clock", traceShareClock);
    dump("share-heard", traceShareHeard);
  }
  if (doShare || doWatch) {
    try {
      const st = await invoke<ShareStats>("get_screen_share_stats");
      log("screenshare-stats", {
        frames_sent: st.frames_sent,
        bytes_sent: st.bytes_sent,
        frames_recv: st.frames_recv,
        frames_dropped: st.frames_dropped,
        bytes_recv: st.bytes_recv,
        width: st.resolution >>> 16,
        height: st.resolution & 0xffff,
        frames_drawn: framesDrawn,
        canvas_draws: canvasDraws,
        // What the stats showed (row 6.1): the mean of the pill's fps over the watch, the
        // freezes it counted, and the share sound's counts
        shown_fps: shown.allN > 0 ? Math.round((shown.allSum / shown.allN) * 10) / 10 : null,
        view: viewStats.read(),
        level: st.level,
        sound: [st.sound_frames, st.sound_lost, st.sound_concealed],
      });
    } catch (e) {
      log("error", { message: `screenshare-stats: ${String(e)}` });
    }
    // Each change of the sharer's quality ladder, ms after the share started
    if (doShare) log("share-ladder", {
        steps: (share as ShareSender).ladderSteps(),
        paced_skips: (share as ShareSender).pacedSkipCount(),
        uplink: (share as ShareSender).uplinkFinds(),
      });
    if (doShare) await invoke("stop_screen_share").catch(() => {});
  }

  // "My measurements are in." The two browsers do not start together — the
  // harness holds the second one until the first has its message in the channel
  // history — so the admin cannot assume the other side is as far along as she
  // is. Without this the kick lands mid-run and the kicked side never reports
  // its voice and video stats.
  await invoke("send_channel_message", { server, content: `wrap-up from ${name}` }).catch(() => {});
  log("wrap-up-sent");

  // Wrap-up: moderation
  if (adminToken && kickTarget) {
    const peerWrapped = () =>
      historyOf(joinedChannelId).some(
        (m) => m.username === kickTarget && m.content === `wrap-up from ${kickTarget}`,
      );
    for (let i = 0; i < 400 && !peerWrapped(); i++) await sleep(50);
    log("peer-wrap-up", { seen: peerWrapped() });
    await sleep(500);
    try {
      await invoke("admin_login", { server, token: adminToken });
      for (let i = 0; i < 50 && !isAdmin; i++) await sleep(100);
      log("admin-login", { ok: isAdmin });
      const target = [...users.values()].find((u) => u.username === kickTarget);
      if (isAdmin && target) {
        await invoke("admin_kick", { server, userId: target.user_id, reason: "e2e kick" });
        log("admin-kicked", { user_id: target.user_id });
        await sleep(1000);
      }
    } catch (e) {
      log("error", { message: `admin: ${String(e)}` });
    }
  } else if (expectKick) {
    for (let i = 0; i < 100 && !kicked; i++) await sleep(100);
    log("kick-observed", { kicked });
  }

  await camera?.finish();
  try {
    await invoke("disconnect", { server });
  } catch {
    // ignore
  }
  log("done");
}
