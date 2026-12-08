// "Copy diagnostics" (row 6.1): the share's stats as plain text for support, from what this
// device counted. Figures only: no names, no ids, no keys, no addresses.

import { percent, type ShareFigures } from "./share-stats.ts";

export interface DiagnosticsInput {
  figures: ShareFigures;
  sharing: boolean;
  watching: boolean;
  /** The sharer's choice in the dialog, and the preset it picked. */
  content: "text" | "video";
  preset: { height: number; fps: number };
  /** Where this runs: "desktop", "android" or "browser", and the app's version. */
  host: string;
  version: string;
}

const seconds = (ms: number) => `${(ms / 1000).toFixed(1)} s`;
const rate = (kbps: number) => `${kbps} kbps`;

/** The summary, one line per figure, as of `now`. */
export function shareDiagnostics(d: DiagnosticsInput, now: Date): string {
  const f = d.figures;
  const lines = [`VoIPC ${d.version} share diagnostics (${d.host}), ${now.toISOString()}`];
  if (d.sharing) {
    lines.push(
      `Sharing: preset ${d.preset.height}p${d.preset.fps}, ${d.content === "video" ? "Video & games" : "Text & slides"}`,
      f.level === null
        ? "  going out: nothing yet"
        : `  going out: ${f.sentSize}, ladder level ${f.level} (${f.levelFps} fps there)`,
      `  sent: ${f.sentFps} fps, ${rate(f.sentKbps)}`,
      `  codec: ${f.codec ?? "not reported"}`,
    );
  }
  if (d.watching) {
    const v = f.view;
    lines.push(
      `Watching: picture ${f.resolution || "none yet"}, ${rate(f.recvKbps)}`,
      `  drawn: ${v.fps} fps (frames that came whole: ${f.cameFps} fps)`,
      `  freezes over 0.2 s in the last minute: ${v.freezes}${v.freezes > 0 ? `, longest ${seconds(v.longestMs)}` : ""}${
        v.frozenMs > 0 ? `, frozen now for ${seconds(v.frozenMs)}` : ""
      }`,
      `  frames lost on the way since the watch began: ${f.framesLost}`,
      f.soundFrames > 0
        ? `  share sound: ${f.soundFrames} frames played, ${f.soundLost} lost on the way (${percent(f.soundLost, f.soundFrames)} %), ${f.soundConcealed} concealed (${percent(f.soundConcealed, f.soundFrames)} %)`
        : "  share sound: none played",
    );
  }
  if (!d.sharing && !d.watching) lines.push("No share sent or watched.");
  return lines.join("\n");
}
