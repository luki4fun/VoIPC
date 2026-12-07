// The camera lane of the web self-test (test-web.sh CAMERA=1, selftest.ts): the sender turns her
// camera on (preview, then "Turn on") with Chromium's fake camera, the viewer watches it on a
// canvas of his own. Logged for the driver's checks: no frame went out before a viewer, frames
// went and were drawn, and the device was closed after a stop, after a move to another room and
// after leaving voice.
//
//   camera=1         this side sends: on at 2 s into its schedule, off camera_secs (default 12) s
//                    later; at the end, on again and then into a room of its own (a channel
//                    switch), on again there and then out of voice
//   watch_camera=1   this side watches the first camera of another that comes on, 3 s after

import { invoke } from "@tauri-apps/api/core";

type Log = (line: string, data?: unknown) => void;

/** The events the lane logs (selftest.ts listens to each). */
export const CAMERA_EVENTS = ["camera-started", "camera-stopped", "camera-own", "camera-refused", "camera-error", "camera-frame"];

interface CameraStats {
  own: { on: boolean; preview: boolean; viewers: number; level: number; frames_sent: number; bytes_sent: number; yields: number; width: number; height: number };
  watched: { user_id: number; frames_recv: number; frames_dropped: number; frames_drawn: number; bytes_recv: number; width: number; height: number }[];
  on: number[];
}

const bridge = () => (window as unknown as { __voipc_web?: Record<string, (...a: unknown[]) => unknown> }).__voipc_web;
/** Whether every track of the camera's stream has ended: the device is closed. */
const ended = (stream: MediaStream | null) => !!stream && stream.getTracks().every((t) => t.readyState === "ended");
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

export function installCamera(params: URLSearchParams, log: Log) {
  const sends = params.get("camera") === "1";
  const watches = params.get("watch_camera") === "1";
  if (!sends && !watches) return null;
  const onForMs = Number(params.get("camera_secs") ?? 12) * 1000;
  let onAt = 0;
  let checkedBefore = false;
  let stoppedAt = 0;
  let seenAt = 0;
  let seenUser = 0;
  let watching = false;
  let windows: ReturnType<typeof setInterval> | null = null;
  const stats = () => invoke<CameraStats>("get_camera_stats");

  /** Turn the camera on as a person does: the preview first, then "Turn on". The device stream. */
  const turnOn = async (): Promise<MediaStream | null> => {
    await invoke("open_camera_preview", { deviceId: null });
    const stream = bridge()?.cameraStream?.() as MediaStream | null;
    log("camera-preview", { live: !!stream && stream.getVideoTracks().every((t) => t.readyState === "live") });
    await invoke("start_camera");
    return stream;
  };

  return {
    /** A camera event, as selftest.ts logs it. */
    onEvent(ev: string, payload: unknown, me: number): void {
      if (ev === "camera-started" && watches && seenUser === 0) {
        const p = payload as { user_id: number };
        if (p.user_id !== me) {
          seenUser = p.user_id;
          seenAt = Date.now();
        }
      }
    },

    /** One turn of the self-test's loop: `sinceStart` ms into this side's schedule. */
    async tick(sinceStart: number, peers: number): Promise<void> {
      try {
        if (sends && onAt === 0 && peers > 0 && sinceStart > 2000) {
          onAt = Date.now();
          await turnOn();
          log("camera-on");
        }
        // Nobody watches yet (the viewer waits 3 s): nothing may have gone out
        if (sends && onAt > 0 && !checkedBefore && Date.now() - onAt > 2500) {
          checkedBefore = true;
          const st = await stats();
          log("camera-before-viewer", { frames_sent: st.own.frames_sent, viewers: st.own.viewers });
        }
        if (sends && onAt > 0 && stoppedAt === 0 && Date.now() - onAt > onForMs) {
          stoppedAt = Date.now();
          const stream = bridge()?.cameraStream?.() as MediaStream | null;
          const st = await stats();
          log("camera-sent", st.own);
          await invoke("stop_camera");
          log("camera-stopped-device", { ended: ended(stream) });
        }
        if (watches && !watching && seenUser !== 0 && Date.now() - seenAt > 3000) {
          watching = true;
          const canvas = document.createElement("canvas");
          document.body.appendChild(canvas);
          bridge()?.setCameraCanvas?.(seenUser, canvas);
          await invoke("watch_cameras", { userIds: [seenUser] });
          log("camera-watch-requested", { user_id: seenUser });
          windows = setInterval(() => {
            stats()
              .then((st) => {
                for (const t of st.watched) log("camera-view", t);
              })
              .catch(() => {});
          }, 2000);
        }
      } catch (e) {
        log("error", { message: `camera: ${String(e)}` });
      }
    },

    /** The end, before the disconnect: on again, then into another room, on again, then out of
     *  voice; the device must close on the move and on leaving (rules 1 and 3, cam-a review F4). */
    async finish(): Promise<void> {
      if (windows !== null) clearInterval(windows);
      if (!sends) return;
      const server = window.location.host;
      try {
        // Still on from the start (the share bench's rows): what it sent, its yields and its level
        if (onAt > 0 && stoppedAt === 0) log("camera-sent", (await stats()).own);
        let stream = await turnOn();
        await sleep(1000);
        // A voice channel made is a move into it: the relay seats its maker there
        await invoke("create_channel", { server, name: "camera-moved", password: null, proximity: "off" });
        for (let i = 0; i < 50 && !ended(stream); i++) await sleep(100);
        const st = await stats();
        log("camera-moved-device", { ended: ended(stream), on: st.own.on });
        stream = await turnOn();
        await sleep(1000);
        await invoke("join_channel", { server, channelId: 0, password: null });
        log("camera-left-device", { ended: ended(stream) });
      } catch (e) {
        log("error", { message: `camera at the end: ${String(e)}` });
      }
    },
  };
}
