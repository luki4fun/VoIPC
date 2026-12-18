<script lang="ts">
  // The share's numbers in the call's stats panel (row 6.1), while we send or watch one: what
  // goes out of ours, what this device drew of the one we watch and how its sound played, and
  // "Copy diagnostics", the same as plain text for support (share-diagnostics.ts: figures only).

  import { isWeb, isAndroidApp } from "../../stores/platform.js";
  import {
    isSharingScreen,
    shareContent,
    shareFigures,
    shareFps,
    shareResolution,
    watchingUserId,
  } from "../../stores/screenshare.js";
  import { percent, rateLabel } from "../../share-stats.js";
  import { shareDiagnostics } from "../../share-diagnostics.js";
  import { appVersion } from "../../build-info.js";

  const f = $derived($shareFigures);
  const sharing = $derived($isSharingScreen);
  const watching = $derived($watchingUserId !== null);
  const sec = (ms: number) => `${(ms / 1000).toFixed(1)} s`;

  /** What the copy did: copied, or the text to copy by hand where the clipboard says no. */
  let copied = $state<"" | "copied">("");
  let manual = $state<string | null>(null);

  async function copy() {
    if (!f) return;
    const text = shareDiagnostics(
      {
        figures: f,
        sharing,
        watching,
        content: $shareContent,
        preset: { height: $shareResolution, fps: $shareFps },
        host: isWeb ? "browser" : isAndroidApp ? "android" : "desktop",
        version: appVersion,
      },
      new Date(),
    );
    try {
      await navigator.clipboard.writeText(text);
      manual = null;
      copied = "copied";
      setTimeout(() => (copied = ""), 2000);
    } catch {
      // No clipboard here (a WebView that says no): shown to copy by hand
      manual = text;
    }
  }
</script>

{#if f && (sharing || watching)}
  <div class="share-stats" role="region" aria-label="Screen share statistics">
    <dl>
      {#if sharing}
        <dt title="What your share goes out at now: the quality ladder lowers it on a small link">Your share</dt>
        <dd>
          {#if f.level === null}nothing sent yet{:else}{f.sentSize}, level {f.level}, {$shareContent === "video" ? "Video" : "Text"}{/if}
        </dd>
        <dt title="Frames that went out whole in the last half second">Sent</dt>
        <dd>{f.sentFps} fps&nbsp;· {rateLabel(f.sentKbps)}</dd>
      {/if}
      {#if watching}
        <dt title="Pictures drawn on this device each second, of the frames that came whole">Drawn</dt>
        <dd>{f.view.fps} of {f.cameFps} fps</dd>
        <dt title="Times the picture stood over 0.2 s while newer frames came or were lost, in the last minute">Freezes</dt>
        <dd>
          {#if f.view.freezes === 0}none{:else}{f.view.freezes}&nbsp;· longest {sec(f.view.longestMs)}{/if}
        </dd>
        <dt title="Frames of the share lost on the way since you started watching">Frames lost</dt>
        <dd>{f.framesLost}</dd>
        {#if f.soundFrames > 0}
          <dt title="The share's sound since you started watching: lost on the way, and patched over">Share sound</dt>
          <dd>
            {percent(f.soundLost, f.soundFrames)} % lost&nbsp;· {percent(f.soundConcealed, f.soundFrames)} % concealed
          </dd>
        {/if}
      {/if}
    </dl>
    <button class="copy" onclick={copy} title="Copy these numbers as text for support: no names, no addresses">
      {copied === "copied" ? "Copied" : "Copy diagnostics"}
    </button>
    {#if manual}
      <textarea class="manual" readonly rows="6" aria-label="Share diagnostics to copy">{manual}</textarea>
    {/if}
  </div>
{/if}

<style>
  .share-stats {
    border-top: 1px solid var(--border);
    margin-top: 4px;
    padding-top: 4px;
  }

  dl {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 2px 10px;
    margin: 0;
  }

  dt {
    color: var(--text-muted);
  }

  dd {
    margin: 0;
    text-align: right;
    font-variant-numeric: tabular-nums;
    color: var(--text-primary);
  }

  .copy {
    margin-top: 4px;
    font-size: var(--fs-micro);
    padding: 2px 8px;
    background: var(--bg-tertiary);
    color: var(--text-secondary);
    border-radius: 4px;
  }

  .copy:hover {
    color: var(--text-primary);
  }

  .manual {
    width: 100%;
    margin-top: 4px;
    font-size: var(--fs-micro);
    font-family: var(--font-mono, monospace);
  }
</style>
