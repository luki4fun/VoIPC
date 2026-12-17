<script lang="ts">
  // Settings > About > "Performance check…": the check's own stage (a share large and four
  // camera tiles in a strip, as in a call), what it measures as it goes, and its result with
  // the two ways it leaves: saved, or an issue page opened to attach it to. VoIPC sends
  // nothing itself. The runner is lib/perf-check.ts; the verdicts perf-check-rules.ts.

  import { onDestroy, onMount } from "svelte";
  import { invoke } from "@tauri-apps/api/core";
  import { backdrop, dialog } from "../../actions/dialog.js";
  import { saveFile } from "../../files.js";
  import { buildLine, appVersion } from "../../build-info.js";
  import { datedFileName, issueUrl, systemLine } from "../../problem-report-rules.js";
  import { CheckStopped, PerfCheckRunner, hostName, type CheckProgress, type StepName } from "../../perf-check.js";
  import { keepPerfCheck, perfCheckSummary, perfCheckText, type PerfCheckRun } from "../../perf-check-report.js";
  import { encoderKeeps60, rule6, rule6Words, webcamFine } from "../../perf-check-rules.js";
  import { voice } from "../../stores/channels.js";
  import { cameraSupport } from "../../stores/camera.js";
  import { isWeb } from "../../stores/platform.js";

  let { onclose }: { onclose: () => void } = $props();

  const STEPS: { step: StepName; name: string }[] = [
    { step: "probe", name: "Screen and graphics" },
    { step: "encode", name: "Encoding" },
    { step: "draw", name: "Drawing: share alone, then with four camera tiles, twice" },
    { step: "webcam", name: "Your camera (optional)" },
  ];

  let shareCanvas = $state<HTMLCanvasElement | null>(null);
  let tileCanvases = $state<(HTMLCanvasElement | null)[]>([null, null, null, null]);
  let runner: PerfCheckRunner | null = null;
  let running = $state(false);
  let progress = $state<CheckProgress | null>(null);
  let done = $state<Set<StepName>>(new Set());
  let result = $state<PerfCheckRun | null>(null);
  let stoppedWhy = $state("");
  let note = $state("");
  /** The browser has a camera (its list names one); the desktop asks the app (`camera_support`). */
  let browserCamera = $state(false);
  const hasCamera = $derived(isWeb ? browserCamera : $cameraSupport.send);
  let webcamLabel = $state("");

  const text = $derived(result ? perfCheckText(result) : "");
  const verdict = $derived(result?.draw && !result.draw.skipped ? rule6(result.draw.windows) : null);

  onMount(() => {
    if (!isWeb) return;
    navigator.mediaDevices
      ?.enumerateDevices()
      .then((d) => (browserCamera = d.some((x) => x.kind === "videoinput")))
      .catch(() => {});
  });

  onDestroy(() => runner?.stop());

  function newRunner(): PerfCheckRunner | null {
    const tiles = tileCanvases.filter((c): c is HTMLCanvasElement => c !== null);
    if (!shareCanvas || tiles.length !== 4) return null;
    return new PerfCheckRunner({ share: shareCanvas, tiles }, (p) => {
      progress = p;
      const order = STEPS.map((s) => s.step);
      done = new Set(order.slice(0, order.indexOf(p.step)).filter((s) => s !== "webcam"));
    });
  }

  async function start() {
    if ($voice || running) return;
    runner?.stop();
    runner = newRunner();
    if (!runner) return;
    running = true;
    stoppedWhy = "";
    note = "";
    result = null;
    done = new Set();
    try {
      const r = await runner.run(buildLine());
      result = r;
      done = new Set(["probe", "encode", "draw"]);
      keepPerfCheck(perfCheckText(r));
    } catch (e) {
      stoppedWhy = e instanceof CheckStopped ? e.message : `The check failed: ${String(e)}`;
    } finally {
      running = false;
      progress = null;
    }
  }

  async function testCamera() {
    if ($voice || running || !result) return;
    runner ??= newRunner();
    if (!runner) return;
    running = true;
    note = "";
    try {
      const w = await runner.webcam(null);
      webcamLabel = "label" in w ? w.label : "";
      result = { ...result, webcam: w };
      done = new Set([...done, "webcam"]);
      keepPerfCheck(perfCheckText(result));
    } catch (e) {
      stoppedWhy = e instanceof CheckStopped ? e.message : `The camera step failed: ${String(e)}`;
    } finally {
      running = false;
      progress = null;
    }
  }

  function stop() {
    runner?.stop();
  }

  function close() {
    runner?.stop();
    onclose();
  }

  async function save() {
    if (!text) return;
    try {
      await saveFile(new TextEncoder().encode(text), datedFileName("voipc-perf-check", new Date()), "text/plain");
      note = "";
    } catch (e) {
      note = `Not saved: ${String(e)}`;
    }
  }

  async function openIssue() {
    if (!result) return;
    const url = issueUrl("performance-check.yml", {
      title: `Performance check: ${verdict ? rule6Words(verdict).split(":")[0] : "result"} (${hostName()})`,
      version: appVersion,
      system: systemLine({ os: hostName(), gpu: result.probe.gpu }),
      summary: perfCheckSummary(result),
    });
    try {
      await invoke("problem_report_open_issue", { url });
      note = "Opened the issue page: save the result, then attach the file there.";
    } catch (e) {
      note = String(e);
    }
  }

  /** A step's mark: while the check runs, done or now; once there is a result, what each step
   *  came to (a skipped drawing step or a camera that failed is no tick). */
  function stateOf(s: StepName): "done" | "now" | "skipped" | "failed" | "" {
    if (progress?.step === s) return "now";
    if (!result) return done.has(s) ? "done" : "";
    switch (s) {
      case "probe":
        return "done";
      case "encode":
        return result.encode === null ? "" : "error" in result.encode ? "failed" : "done";
      case "draw":
        return result.draw === null ? "" : result.draw.skipped ? "skipped" : "done";
      case "webcam":
        return result.webcam === null ? "" : "error" in result.webcam ? "failed" : "done";
    }
  }
</script>

<div class="overlay" role="presentation" onclick={backdrop(close)}>
  <div class="check" use:dialog={{ onclose: close }}>
    <h3 class="dialog-title">Performance check</h3>
    <p class="body">
      About 2 minutes on this device; nothing is sent. It encodes a test screen share and a test camera
      as a call does, then plays them here, the share alone and with four camera tiles, and measures how
      smoothly they are drawn. Keep this window in front while it runs.
    </p>
    {#if $voice}
      <p class="error" role="alert">Leave the voice room first: the check does not run during a call.</p>
    {/if}

    <div class="stage" aria-label="The check's test share and camera tiles">
      <canvas class="share" bind:this={shareCanvas} width="1920" height="1080"></canvas>
      <div class="strip">
        {#each [0, 1, 2, 3] as k (k)}
          <canvas class="tile" bind:this={tileCanvases[k]} width="640" height="360"></canvas>
        {/each}
      </div>
    </div>

    <ol class="steps">
      {#each STEPS as s (s.step)}
        {@const st = stateOf(s.step)}
        <li class={st}>
          <span class="mark" aria-hidden="true">{st === "done" ? "✓" : st === "now" ? "…" : st === "skipped" ? "–" : st === "failed" ? "✗" : "·"}</span>
          {s.name}
          {#if st === "now" && progress}
            <span class="doing">— {progress.doing}{progress.secondsLeft !== undefined ? ` (${progress.secondsLeft} s)` : ""}</span>
          {/if}
        </li>
      {/each}
    </ol>

    {#if stoppedWhy}<p class="error" role="alert">{stoppedWhy}</p>{/if}

    {#if result}
      <div class="result" role="status">
        {#if verdict}
          <p class="verdict {verdict.verdict}">{rule6Words(verdict)}</p>
        {:else if result.draw?.skipped}
          <p class="verdict not_decided">Drawing skipped: {result.draw.skipped}</p>
        {/if}
        {#if result.encode && !("error" in result.encode)}
          <p>
            Share encoder {result.encode.share.encoder}:
            {encoderKeeps60(result.encode.share.encode_ms, result.encode.share.encode_timed) ? "keeps 60 fps" : "too slow for 60 fps"}
            (p95 {result.encode.share.encode_ms.p95.toFixed(1)} ms a frame)
          </p>
        {:else if result.encode && "error" in result.encode}
          <p class="error">Encoding failed: {result.encode.error}</p>
        {/if}
        {#if result.webcam && !("error" in result.webcam)}
          <p>
            Camera{webcamLabel ? ` (${webcamLabel})` : ""}: {result.webcam.fps.toFixed(1)} fps,
            {webcamFine(result.webcam.fps) ? "fine" : "fewer frames than a fluid picture needs"}
          </p>
        {:else if result.webcam && "error" in result.webcam}
          <p class="error">Camera: {result.webcam.error}</p>
        {/if}
        <details>
          <summary>The whole result</summary>
          <pre class="text">{text}</pre>
        </details>
      </div>
    {/if}

    {#if note}<p class="note" role="status">{note}</p>{/if}

    <div class="actions">
      <button class="btn btn-secondary" onclick={close}>Close</button>
      {#if running}
        <button class="btn btn-secondary" onclick={stop}>Stop</button>
      {:else}
        {#if result && hasCamera}
          <button class="btn btn-secondary" disabled={!!$voice} onclick={testCamera}>Test my camera</button>
        {/if}
        {#if result}
          <button class="btn btn-secondary" onclick={openIssue}>Open GitHub issue</button>
          <button class="btn btn-secondary" onclick={save}>Save result…</button>
        {/if}
        <button class="btn btn-primary" disabled={!!$voice} onclick={start}>{result || stoppedWhy ? "Run again" : "Start"}</button>
      {/if}
    </div>
  </div>
</div>

<style>
  .overlay {
    position: fixed;
    inset: 0;
    z-index: var(--z-dialog-over);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--sp-4);
    background: var(--scrim);
  }

  .check {
    width: min(820px, 100%);
    max-height: calc(100dvh - 32px);
    overflow-y: auto;
    padding: var(--sp-6);
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    box-shadow: var(--shadow-dialog);
    display: flex;
    flex-direction: column;
    gap: var(--sp-3);
  }

  .dialog-title {
    font-size: var(--fs-xl);
    color: var(--text-primary);
  }

  .body {
    font-size: var(--fs-md);
    line-height: 1.5;
    color: var(--text-primary);
  }

  .stage {
    display: flex;
    flex-direction: column;
    gap: var(--sp-2);
    padding: var(--sp-2);
    background: var(--well);
    border-radius: var(--r-sm);
  }

  .share {
    width: 100%;
    aspect-ratio: 16 / 9;
    background: #000;
    border-radius: var(--r-sm);
  }

  .strip {
    display: grid;
    grid-template-columns: repeat(4, 1fr);
    gap: var(--sp-2);
  }

  .tile {
    width: 100%;
    aspect-ratio: 16 / 9;
    background: #000;
    border-radius: var(--r-sm);
  }

  .steps {
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: var(--sp-1);
    font-size: var(--fs-md);
    color: var(--text-secondary);
  }

  .steps .now,
  .steps .done {
    color: var(--text-primary);
  }

  .steps .failed {
    color: var(--danger);
  }

  .mark {
    display: inline-block;
    width: 1.2em;
  }

  .doing {
    color: var(--text-secondary);
  }

  .result {
    display: flex;
    flex-direction: column;
    gap: var(--sp-1);
    font-size: var(--fs-md);
    color: var(--text-primary);
  }

  .verdict {
    font-weight: 600;
  }

  .verdict.fail {
    color: var(--danger);
  }

  .text {
    max-height: 240px;
    overflow: auto;
    padding: var(--sp-2);
    background: var(--well);
    border-radius: var(--r-sm);
    font-family: ui-monospace, "Cascadia Code", Consolas, monospace;
    font-size: var(--fs-sm);
    color: var(--text-secondary);
    white-space: pre;
  }

  .note {
    font-size: var(--fs-sm);
    color: var(--text-secondary);
  }

  .error {
    font-size: var(--fs-sm);
    color: var(--danger);
  }

  .actions {
    display: flex;
    justify-content: flex-end;
    flex-wrap: wrap;
    gap: var(--sp-2);
    margin-top: var(--sp-2);
  }
</style>
