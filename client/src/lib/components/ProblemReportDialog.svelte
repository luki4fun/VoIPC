<script lang="ts">
  // Settings > About > "Report a problem…": the person's words and the whole report, shown
  // before it goes anywhere, and the three ways it leaves: saved, copied, or an issue page
  // opened for them to attach it to. VoIPC itself sends nothing (problem-report.ts gathers,
  // problem-report-rules.ts blanks). Not chat/ReportDialog, which reports a message to
  // moderators.

  import { onMount } from "svelte";
  import { invoke } from "@tauri-apps/api/core";
  import { backdrop, dialog } from "../actions/dialog.js";
  import { saveFile } from "../files.js";
  import { datedFileName } from "../problem-report-rules.js";
  import { gatherReport, reportIssueUrl, reportText, type GatheredReport } from "../problem-report.js";

  interface Props {
    /** What VoIPC said, for a report asked for from an error: stands in the report as it is. */
    about?: string;
    onclose: () => void;
  }
  let { about = "", onclose }: Props = $props();

  /** Where a security problem goes instead (SECURITY.md): shown to copy, never opened. */
  const ADVISORY_URL = "https://github.com/luki4fun/voipc/security/advisories/new";

  let words = $state("");
  let gathered = $state<GatheredReport | null>(null);
  let gatherError = $state("");
  /** What the last button did, or why it could not. */
  let note = $state("");
  let reportBox = $state<HTMLTextAreaElement | null>(null);

  /** The report as it stands, made again as the words change. Its time is when it was made. */
  const report = $derived(gathered ? reportText(gathered, words, about, new Date()) : "");

  onMount(() => {
    gatherReport()
      .then((g) => (gathered = g))
      .catch((e) => (gatherError = `The report could not be put together: ${String(e)}`));
  });

  async function save() {
    if (!report) return;
    try {
      await saveFile(new TextEncoder().encode(report), datedFileName("voipc-report", new Date()), "text/plain");
      note = "";
    } catch (e) {
      note = `Not saved: ${String(e)}`;
    }
  }

  async function copyText(text: string, box: HTMLTextAreaElement | HTMLInputElement | null) {
    try {
      await navigator.clipboard.writeText(text);
      note = "Copied.";
    } catch {
      // No clipboard here (a WebView that says no): selected, to copy by hand
      box?.focus();
      box?.select();
      note = "The clipboard said no: the text is selected, copy it with Ctrl+C.";
    }
  }

  async function openIssue() {
    if (!gathered) return;
    try {
      await invoke("problem_report_open_issue", { url: reportIssueUrl(gathered, words) });
      note = "Opened the issue page: save the report, then attach the file there.";
    } catch (e) {
      note = String(e);
    }
  }

  let advisoryBox = $state<HTMLInputElement | null>(null);
</script>

<div class="overlay" role="presentation" onclick={backdrop(onclose)}>
  <div class="report" use:dialog={{ onclose }}>
    <h3 class="dialog-title">Report a problem</h3>
    <p class="body">
      VoIPC sends nothing. Save the report and attach it to the issue. Names and server addresses are
      blanked: read it first. It includes your audio and camera device names.
    </p>

    {#if about}<p class="about">{about}</p>{/if}

    <label class="field">
      <span>What happened?</span>
      <textarea
        class="words"
        rows="4"
        bind:value={words}
        placeholder="What you did, what you expected, what happened instead."
      ></textarea>
    </label>

    <label class="field">
      <span>The report</span>
      {#if gatherError}
        <p class="error" role="alert">{gatherError}</p>
      {:else}
        <textarea
          class="text"
          rows="12"
          readonly
          bind:this={reportBox}
          value={gathered ? report : "Gathering…"}
          aria-busy={!gathered}
        ></textarea>
      {/if}
    </label>

    <p class="security">
      A security problem goes to the private advisory page instead, never into a public issue:
    </p>
    <div class="advisory">
      <input class="link" readonly value={ADVISORY_URL} bind:this={advisoryBox} aria-label="Private advisory page" />
      <button class="btn btn-secondary" onclick={() => copyText(ADVISORY_URL, advisoryBox)}>Copy link</button>
    </div>

    {#if note}<p class="note" role="status">{note}</p>{/if}

    <div class="actions">
      <button class="btn btn-secondary" onclick={onclose}>Close</button>
      <button class="btn btn-secondary" disabled={!gathered} onclick={() => copyText(report, reportBox)}>Copy</button>
      <button class="btn btn-secondary" disabled={!gathered} onclick={openIssue}>Open GitHub issue</button>
      <button class="btn btn-primary" disabled={!gathered} onclick={save}>Save report…</button>
    </div>
  </div>
</div>

<style>
  .overlay {
    position: fixed;
    inset: 0;
    /* Over every other dialog: an error in one of them opens it */
    z-index: var(--z-picker);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--sp-4);
    background: var(--scrim);
  }

  .report {
    width: min(760px, 100%);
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

  .body,
  .security {
    font-size: var(--fs-md);
    line-height: 1.5;
    color: var(--text-primary);
  }

  .security {
    color: var(--text-secondary);
  }

  .about {
    padding: var(--sp-2) var(--sp-3);
    border-left: 3px solid var(--danger);
    font-size: var(--fs-body);
    overflow-wrap: anywhere;
  }

  .field {
    display: flex;
    flex-direction: column;
    gap: var(--sp-1);
    font-size: var(--fs-sm);
    color: var(--text-secondary);
  }

  textarea,
  .link {
    width: 100%;
    padding: var(--sp-2);
    background: var(--bg-tertiary);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    color: var(--text-primary);
    font-size: var(--fs-body);
  }

  .words {
    resize: vertical;
  }

  .text {
    resize: vertical;
    font-family: ui-monospace, "Cascadia Code", Consolas, monospace;
    font-size: var(--fs-sm);
    white-space: pre;
    background: var(--well);
    color: var(--text-secondary);
  }

  .advisory {
    display: flex;
    gap: var(--sp-2);
  }

  .link {
    flex: 1;
    min-width: 0;
    font-family: ui-monospace, "Cascadia Code", Consolas, monospace;
    font-size: var(--fs-sm);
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
