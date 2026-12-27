<script lang="ts">
  // "Tell the developer": the person's words, what goes along, and the ways a report leaves this
  // device: sent sealed to the developer's inbox (a build that has one), saved, copied, or an
  // issue page opened for them to attach it to. Nothing leaves before a press, and what a press
  // sends stands in the box (problem-report.ts gathers, problem-report-rules.ts blanks). Not
  // chat/ReportDialog, which reports a message to moderators.

  import { onMount } from "svelte";
  import { invoke } from "@tauri-apps/api/core";
  import { backdrop, dialog } from "../actions/dialog.js";
  import { saveFile } from "../files.js";
  import { datedFileName } from "../problem-report-rules.js";
  import { bareReport, gatherReport, reportIssueUrl, reportText, type GatheredReport } from "../problem-report.js";
  import { isWeb } from "../stores/platform.js";

  interface Props {
    /** What VoIPC said, for a report asked for from an error: stands in the report as it is. */
    about?: string;
    onclose: () => void;
  }
  let { about = "", onclose }: Props = $props();

  /** Where a security problem goes instead (SECURITY.md): shown to copy, never opened. */
  const ADVISORY_URL = "https://github.com/luki4fun/voipc/security/advisories/new";

  let words = $state("");
  let contact = $state("");
  /** Only by the person's own tick, whichever way the report goes. */
  let details = $state(false);
  let gathered = $state<GatheredReport | null>(null);
  /** The developer's inbox (`problem_report_inbox`): null when this build sends no reports. */
  let inbox = $state<{ host: string; reader: string; through: string | null } | null>(null);
  /** Whether that is known yet: until then neither way is offered. */
  let asked = $state(false);
  let sending = $state(false);
  /** The sent report's reference. */
  let sent = $state("");
  let sendError = $state("");
  /** What the last button did, or why it could not. */
  let note = $state("");
  let reportBox = $state<HTMLTextAreaElement | null>(null);
  let sentBox = $state<HTMLInputElement | null>(null);
  // Send went with the form, and the focus with it: Escape no longer reached the dialog
  $effect(() => sentBox?.focus());
  let advisoryBox = $state<HTMLInputElement | null>(null);

  /** The report as it stands, made again as the words change. Its time is when it was made.
   *  The contact goes to the inbox only: a file ends up in a public issue. */
  const text = (withContact: boolean) =>
    gathered ? reportText(gathered, { words, about, contact: withContact ? contact : "", details }, new Date()) : "";
  const report = $derived(text(inbox !== null));

  onMount(() => {
    gatherReport()
      .then((g) => (gathered = g))
      // The words can still go
      .catch((e) => (gathered = bareReport(String(e))));
    invoke<typeof inbox>("problem_report_inbox")
      .then((i) => (inbox = i ?? null))
      .catch(() => {})
      .finally(() => (asked = true));
  });

  async function send() {
    if (!report || sending) return;
    sending = true;
    sendError = "";
    note = "";
    try {
      sent = await invoke<string>("problem_report_send", { text: report });
    } catch (e) {
      sendError = String(e);
    } finally {
      sending = false;
    }
  }

  async function save() {
    const file = text(false);
    if (!file) return;
    try {
      await saveFile(new TextEncoder().encode(file), datedFileName("voipc-report", new Date()), "text/plain");
      note = "";
    } catch (e) {
      note = `Not saved: ${String(e)}`;
    }
  }

  async function copyText(copy: string, box: HTMLTextAreaElement | HTMLInputElement | null) {
    try {
      await navigator.clipboard.writeText(copy);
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
</script>

{#snippet shown()}
  <textarea
    class="text"
    rows="12"
    readonly
    bind:this={reportBox}
    value={gathered ? report : "Gathering…"}
    aria-busy={!gathered}
    aria-label="The report"
  ></textarea>
{/snippet}

{#snippet otherWays()}
  <div class="row">
    <button class="btn btn-secondary" disabled={!gathered} onclick={() => copyText(text(false), reportBox)}>Copy</button>
    <button class="btn btn-secondary" disabled={!gathered} onclick={openIssue}>Open GitHub issue</button>
    <button class="btn {inbox ? 'btn-secondary' : 'btn-primary'}" disabled={!gathered} onclick={save}>Save as file…</button>
  </div>
  <p class="quiet">A security problem never goes into a public issue. It has a private page:</p>
  <div class="row">
    <input class="link" readonly value={ADVISORY_URL} bind:this={advisoryBox} aria-label="Private advisory page" />
    <button class="btn btn-secondary" onclick={() => copyText(ADVISORY_URL, advisoryBox)}>Copy link</button>
  </div>
{/snippet}

<div class="overlay" role="presentation" onclick={backdrop(onclose)}>
  <div class="report" use:dialog={{ onclose }}>
    <h3 class="dialog-title">Tell the developer</h3>

    {#if sent}
      <p class="body" role="status">Sent, thank you. Its reference is:</p>
      <div class="row">
        <input class="link" readonly value={sent} bind:this={sentBox} aria-label="Reference" data-report-sent />
        <button class="btn btn-secondary" onclick={() => copyText(sent, sentBox)}>Copy</button>
      </div>
      <p class="quiet">Name it to ask about the report, or to have it deleted.</p>
      {#if note}<p class="note" role="status">{note}</p>{/if}
      <div class="actions"><button class="btn btn-primary" onclick={onclose}>Close</button></div>
    {:else}
      {#if about}<p class="about">{about}</p>{/if}

      <label class="field">
        <span>What happened?</span>
        <textarea
          rows="4"
          bind:value={words}
          placeholder="What you did, what you expected, what happened instead."
        ></textarea>
      </label>

      <label class="check">
        <input type="checkbox" bind:checked={details} />
        <span>
          Add technical details
          <span class="quiet">
            VoIPC's log, this device, and the names of its microphones, speakers and cameras. Names of people and
            servers are blanked. Most problems can only be found with them.
          </span>
        </span>
      </label>

      {#if inbox}
        <label class="field">
          <span>How to reach you, if you want an answer (optional)</span>
          <input type="text" bind:value={contact} autocomplete="off" />
        </label>
      {/if}

      {#if inbox}
        <details>
          <summary>Show exactly what is sent</summary>
          {@render shown()}
        </details>
        <details>
          <summary>Who reads it, and for how long it is kept</summary>
          <p class="quiet" data-report-notice>
            {inbox.reader} reads it, to find and fix the problem (the legitimate interest in an app that works). It is
            encrypted on this device for them alone. The server it waits on, {inbox.host}{inbox.through
              ? `, and ${inbox.through}, whose network stands in front of it, see`
              : ", sees"} your internet address{isWeb ? ", the address of this page" : ""}, the time and the size, not the
            report. It is deleted there after 30 days, and the opened copy once the problem is dealt with. Tell them its reference to see it
            or to have it deleted. You can also complain to a data protection authority.
            {#if isWeb}The server that gave you this page could read what you type into it, as everywhere on the web.{/if}
          </p>
        </details>
        <details>
          <summary>Other ways</summary>
          {@render otherWays()}
        </details>
      {:else if asked}
        <p class="body">
          Nothing is sent from here. Save the report and attach it to a GitHub issue; read it first, an issue is public.
        </p>
        {@render shown()}
        {@render otherWays()}
      {/if}

      {#if note}<p class="note" role="status">{note}</p>{/if}
      {#if sendError}
        <p class="error" role="alert">Not sent. {sendError}</p>
      {/if}

      <div class="actions">
        {#if inbox}<span class="quiet promise">Nothing is sent until you press Send.</span>{/if}
        <button class="btn btn-secondary" onclick={onclose}>Close</button>
        {#if inbox}
          {#if sendError}<button class="btn btn-secondary" onclick={save}>Save as file…</button>{/if}
          <button
            class="btn btn-primary"
            disabled={!gathered || sending || (!words.trim() && !about && !details)}
            onclick={send}
          >
            {sending ? "Sending…" : sendError ? "Try again" : "Send"}
          </button>
        {/if}
      </div>
    {/if}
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
    width: min(620px, 100%);
    max-height: 100%;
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

  .quiet {
    font-size: var(--fs-sm);
    line-height: 1.5;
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
  input[type="text"],
  .link {
    width: 100%;
    padding: var(--sp-2);
    background: var(--bg-tertiary);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    color: var(--text-primary);
    font-size: var(--fs-body);
  }

  textarea {
    resize: vertical;
  }

  .check {
    display: flex;
    align-items: flex-start;
    gap: var(--sp-2);
    font-size: var(--fs-md);
    color: var(--text-primary);
  }

  .check .quiet {
    display: block;
  }

  details > :global(* + *) {
    margin-top: var(--sp-2);
  }

  summary {
    cursor: pointer;
    font-size: var(--fs-body);
    color: var(--text-primary);
  }

  .text {
    font-family: ui-monospace, "Cascadia Code", Consolas, monospace;
    font-size: var(--fs-sm);
    white-space: pre;
    overflow-x: auto; /* its lines do not wrap (app.css hides this bar on the others) */
    background: var(--well);
    color: var(--text-secondary);
  }

  .row {
    display: flex;
    flex-wrap: wrap;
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
    align-items: center;
    justify-content: flex-end;
    flex-wrap: wrap;
    gap: var(--sp-2);
    margin-top: var(--sp-2);
  }

  .promise {
    margin-right: auto;
  }
</style>
