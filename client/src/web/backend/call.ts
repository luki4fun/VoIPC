// Which connection carries the call: the media modules are attached to it, and to no other. They
// are single (one mic, one mixer, one viewer), so they serve exactly one session: the one whose
// voice channel we are in.

import { audio } from "./audio";
import { video } from "./video";
import { share } from "./share";
import type { Session } from "./session";
import { gkPageState } from "./page";
import { joinMovesNobody } from "./types";

/**
 * The session the media modules are attached to, or null when we are in no
 * voice channel anywhere. Stored rather than derived from `channelId !== 0`:
 * during a switch the old server keeps its channel id until its own UserList
 * arrives, and for that round trip both would claim voice.
 */
export let voiceOwner: Session | null = null;

/** The session whose voice channel we are in, or null. */
export function voiceSession(): Session | null {
  return voiceOwner;
}

/**
 * Whether a join of `channelId` would move nobody: `s` stands in that voice room and carries
 * the call. Such a join is not sent and ends nothing here (what we watch): a relay before
 * 1.18.0-rc.2 took it as a leave and a join, which exited our seat in the room's keys and left
 * us deaf and unheard there. Standing in the room while the call is on another server, the
 * join is our way back and does go out. The desktop app's `seat.rs` `stands_in`.
 */
export function standsIn(s: Session, channelId: number): boolean {
  return joinMovesNobody(channelId, voiceOwner === s, s.channelId);
}

/** Hand the media modules to `s`, detaching them from the previous owner. */
function attachVoice(s: Session): void {
  detachVoice();
  voiceOwner = s;
  audio.attach(s);
  video.attach(s);
  share.attach(s);
}

export function detachVoice(): void {
  if (!voiceOwner) return;
  // Its frames go to the media modules, which move or stop now
  voiceOwner.watch.closeEdge();
  // Our camera is the call's: its device closes when the call leaves this connection
  voiceOwner.camera.stop();
  voiceOwner.cameras.forget();
  voiceOwner = null;
  audio.detach();
  video.detach();
  share.detach();
}

/**
 * `s` confirmed a voice channel: it is the voice session now, whoever held
 * voice before. The latest confirmation wins, so a join the UI did not start
 * (create-channel auto-join, an accepted invite) moves voice too. This is the
 * only place the backend leaves voice on its own.
 */
export function takeVoice(s: Session): void {
  const previous = voiceOwner;
  if (previous === s) return;
  // No await inside: the capture closes and the EOT goes out to the old room
  // before the media modules move.
  void audio.stopTransmit();
  // Moved before the leave: detaching stops a share of ours there, and a
  // StopScreenShare that arrives after the leave is answered with an error.
  attachVoice(s);
  gkPageState();
  // ponytail: sent once, no retry. A server that refuses the leave keeps us
  // listed in its room, but our audio there is already closed here; the join
  // budget (channel_budget + 4, refilling 2/s) makes a refusal unlikely.
  previous?.sendControl({ JoinChannel: { channel_id: 0, password: null } });
}
