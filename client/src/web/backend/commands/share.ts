// Screen share: starting, stopping and watching one.
// Each entry mirrors the Tauri command of the same name.

import { video } from "../video";
import { share } from "../share";
import { fail, u32, voice } from "./args";
import { shareContentOf } from "../../../lib/share-rules";
import type { ShareStats } from "../../../lib/share-stats";
import { audio } from "../audio";
import type { Handler } from "./args";

export const shareCommands: Record<string, Handler> = {
  watch_screen_share: ({ sharerUserId }) => voice().watch.watchScreenShare(u32(sharerUserId, "sharerUserId")),
  stop_watching_screen_share: () => voice().watch.stopWatchingScreenShare(),
  // Our own share's half, the watched share's, and its sound's (control.rs ShareStats)
  get_screen_share_stats: (): ShareStats => {
    voice();
    return { ...share.getStats(), ...video.getStats(), ...audio.mixer.shareSound() };
  },
  // The browser opens its own source picker, so sourceType/sourceId are unused
  start_screen_share: ({ resolution, fps }) => {
    voice();
    return share.start(u32(resolution, "resolution"), u32(fps, "fps"));
  },
  // getDisplayMedia has no switch: the button is hidden on web, and stopping
  // first would leave the share down if the user then cancelled the picker.
  switch_screen_share_source: () =>
    fail("Switching the source is not available in the browser — stop sharing and share again"),
  stop_screen_share: ({ tell }) => share.stop(tell !== false),
  // The browser's picker enumerates sources itself
  enumerate_displays: () => [],
  enumerate_windows: () => [],
  start_screen_capture: ({ resolution, fps, content }) =>
    share.startEncoding(u32(resolution, "resolution"), u32(fps, "fps"), shareContentOf(content)),
  stop_screen_capture: () => share.stopEncoding(),
  toggle_screen_audio: () => share.toggleAudio(),
  // Browsers pick their own codec (H.264 where they can encode it, else VP9)
  set_screen_share_codec: () => {},
};
