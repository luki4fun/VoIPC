// Watching someone's share on one connection: whose, from where (the relay or an edge,
// edge-view.ts), and its frames on to video.ts. Sharing our own is share.ts.
//
// A watch starts when the relay confirms it (`WatchingScreenShare`): asking changes nothing here,
// so a refused one leaves the share watched before as it is. network/share.rs does the same.

import { wasm } from "./wasm";
import { openEdgeView } from "./transport";
import { EdgeView, packetSender } from "./edge-view";
import { audio } from "./audio";
import { video } from "./video";
import { voiceOwner } from "./call";
import type { Session } from "./session";

/** Fields of a decoded ServerMessage variant. */
type Body = Record<string, any>;

export class ShareWatch {
  readonly s: Session;

  constructor(s: Session) {
    this.s = s;
  }

  /** The sharer the relay sends us (0 = none). */
  private watchingUserId = 0;

  /** We asked for a watch and did not stop since: one the relay confirms without it is stopped. */
  private wanted = false;

  /** The media edge the watched share comes from, when the relay placed us on one (protocol 26). */
  edge: EdgeView | null = null;

  /** Whether a packet of a share, its picture or its sound, is the watched one's. Anyone else's in
   *  the room opens here just as well, and showed under the name of the one watched. The viewer
   *  starts at the relay's confirmation, so nothing before that is taken (network/share.rs
   *  `WatchedIds`, whose decoder takes the first keyframe earlier). */
  takes(bytes: Uint8Array): boolean {
    const sender = packetSender(bytes);
    return sender !== 0 && sender === this.watchingUserId;
  }

  /** A confirmed move to another room: what we watched belonged to the old one. Told to the
   *  relay and the page. */
  forceStop(): void {
    if (!this.stopWatching()) return;
    this.s.emit("screen-share-force-stopped");
    if (this.s === voiceOwner) video.stopWatching();
  }

  /** The watch is over here, whoever ended it. Whether there was one. */
  private clearWatching(): boolean {
    const was = this.watchingUserId !== 0;
    this.watchingUserId = 0;
    this.closeEdge();
    return was;
  }

  watchScreenShare(sharerUserId: number): void {
    this.wanted = true;
    // decodes (protocol 28): nothing said of our decoders, since no sharer picks AV1 yet
    this.s.sendControl({ WatchScreenShare: { sharer_user_id: sharerUserId, decodes: 0 } });
  }

  /** Not watching, it only takes back an ask still out. */
  stopWatchingScreenShare(): void {
    if (this.stopWatching() && this.s.carriesVoice()) video.stopWatching();
  }

  /** SessionContext: used by the video module when it gives up on a stream. Whether there was
   *  a watch to stop. */
  stopWatching(): boolean {
    this.wanted = false;
    if (!this.clearWatching()) return false;
    this.s.sendControl("StopWatchingScreenShare");
    return true;
  }

  /**
   * `WatchAt` (protocol 26): the share we watch comes from this edge now, or
   * over this connection again (`edge` undefined). Only the voice session
   * watches, and one about a share we are not watching is late news.
   */
  onWatchAt(sharerUserId: number, placement: bigint | number, edge: unknown): void {
    if (!this.s.carriesVoice() || sharerUserId === 0 || sharerUserId !== this.watchingUserId) return;
    if (edge == null) this.closeEdge();
    else this.edgeView().watchAt(sharerUserId, placement, edge);
  }

  /** Leave the share's edge, if we are on one: its frames stop reaching the viewer at once. */
  closeEdge(): void {
    this.edge?.close();
  }

  private edgeView(): EdgeView {
    this.edge ??= new EdgeView({
      open: (view, handlers) =>
        openEdgeView(view.host, view.port, view.cert_hashes, view.ticket, handlers, wasm()),
      edgeFailed: (sharerUserId, placement) =>
        this.s.sendControl({ EdgeFailed: { sharer_user_id: sharerUserId, placement } }),
      video: (bytes) => this.onEdgeVideo(bytes),
      datagram: (bytes) => {
        if (this.s.carriesVoice()) audio.mixer.onScreenAudioPacket(bytes);
      },
      tunnel: () => this.s.transport?.tcp ?? false,
      state: (e) => this.s.emit("edge-view", e),
    });
    return this.edge;
  }

  /**
   * A record from the edge, into the viewer as one from the relay would go.
   * Whether it completed a frame that decrypted is what the viewer counts as
   * received: the edge's watchdog goes by that, not by bytes.
   */
  private onEdgeVideo(bytes: Uint8Array): boolean {
    if (!this.s.carriesVoice()) return false;
    const before = video.getStats().frames_recv;
    video.onVideoPacket(bytes);
    return video.getStats().frames_recv > before;
  }

  handleWatchingScreenShare(b: Body): void {
    this.watchingUserId = b.sharer_user_id;
    // Stopped, or the call left, while the ask was out
    if (!this.wanted) return void this.stopWatching();
    // An edge of the share watched before is not this one's; the same share watched again keeps
    // its edge until the relay's next WatchAt
    if (this.edge && this.edge.sharer !== b.sharer_user_id) this.closeEdge();
    this.s.emit("watching-screenshare", { sharer_user_id: b.sharer_user_id, codec: b.codec });
    if (this.s.carriesVoice()) {
      video
        .startWatching(b.sharer_user_id, b.codec, b.same_clock === true)
        .catch((e) => console.error("failed to start watching:", e));
    }
  }

  handleStoppedWatchingScreenShare(b: Body): void {
    this.clearWatching();
    this.s.emit("stopped-watching-screenshare", { reason: b.reason });
    if (this.s.carriesVoice()) video.stopWatching();
  }
}
