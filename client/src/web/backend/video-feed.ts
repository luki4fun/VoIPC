// One video stream's encrypted fragments into whole frames, in frame id order: its wasm assembler,
// and the deadline that gives up a missing frame when no fragment comes to do it. The share's
// viewer (video.ts) runs one, and each camera tile we watch (camera-view.ts) its own.

import type { AssembledFrame, MediaKeys, VideoAssembler } from "./wasm";

export class VideoFeed {
  private readonly assembler: VideoAssembler;
  private readonly onFrame: (f: AssembledFrame) => void;
  /** Gives up a frame that is missing, when no fragment comes to do it (`assembler.deadline()`). */
  private reorderTimer: ReturnType<typeof setTimeout> | null = null;
  private closed = false;

  /** `onFrame` gets each whole frame, in frame id order. */
  constructor(assembler: VideoAssembler, onFrame: (f: AssembledFrame) => void) {
    this.assembler = assembler;
    this.onFrame = onFrame;
  }

  /**
   * One fragment, opened with `keys` for `channelId`; throws when it does not open. Its own
   * keyframe flag comes back (a viewer waiting for a key asks again on every delta).
   */
  push(keys: MediaKeys, channelId: number, bytes: Uint8Array): { is_keyframe: boolean } {
    const r = this.assembler.push(keys, channelId, bytes, performance.now());
    for (const f of r.frames) this.onFrame(f);
    this.armReorderTimer();
    return r;
  }

  /** Stops the deadline and frees the assembler; nothing comes out after this. */
  close(): void {
    if (this.closed) return;
    this.closed = true;
    if (this.reorderTimer !== null) clearTimeout(this.reorderTimer);
    this.reorderTimer = null;
    this.assembler.free();
  }

  /** A whole frame waits for a missing one: give it up at the assembler's deadline if no
   *  fragment comes first (a still screen sends nothing for seconds). */
  private armReorderTimer(): void {
    if (this.reorderTimer !== null) clearTimeout(this.reorderTimer);
    this.reorderTimer = null;
    const at = this.assembler.deadline();
    if (at === undefined) return;
    this.reorderTimer = setTimeout(() => {
      this.reorderTimer = null;
      if (this.closed) return;
      for (const f of this.assembler.poll(performance.now())) this.onFrame(f);
      this.armReorderTimer();
    }, Math.max(0, at - performance.now()));
  }
}
