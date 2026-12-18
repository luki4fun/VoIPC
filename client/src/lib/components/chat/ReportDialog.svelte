<script lang="ts">
  import ChatDialog from "./ChatDialog.svelte";
  import { invoke } from "@tauri-apps/api/core";
  import { channels, currentChannelId } from "../../stores/channels.js";
  import { addNotification } from "../../stores/notifications.js";
  import { account } from "../../stores/account.js";
  import { noteReported, reportTakers } from "../../stores/powers.js";
  import { myRestriction } from "../../stores/restrictions.js";
  import { ensureAwayDm } from "../../stores/chat.js";
  import { shortName } from "../../username.js";
  import { MAX_REPORT_WHY, reportMark, takersFor, type NotATaker } from "../../report-rules.js";
  import type { ChatMessage, FileConv } from "../../types.js";
  import { copyTo } from "../../stores/chat-send.js";
  import { onDestroy, untrack } from "svelte";
  // Reporting a message: one direct message per person who takes reports, carrying a marked
  // forward (report-rules.ts). The relay answers who; it never sees that this is a report.

  let {
    reporting,
    quote,
    onclose,
    onSlowPost,
  }: {
    reporting: { m: ChatMessage; from: FileConv | null; server: string; channel: string; writer: NotATaker };
    /** The message as one line (the panel's `oneLine`). */
    quote: string;
    onclose: () => void;
    onSlowPost: () => void;
  } = $props();

  /** Unticked, by name. */
  let reportOff = $state.raw<readonly string[]>([]);
  let reportWhy = $state("");
  /** Keep a sealed copy for those away. Cloud copies on have said yes already. */
  let reportKeep = $state(false);
  /** Its file goes too, which shows the relay where it came from (`forward_file`). */
  let reportFile = $state(true);
  let reportNoAnswer = $state(false);
  let reportWaiting: ReturnType<typeof setTimeout> | undefined;

  /** chat_rate is 5 at once and 5 a second, and a report comes right after reading. */
  const REPORT_GAP_MS = 250;
  const REPORT_NO_ANSWER_MS = 6000;

  // Opened (the panel mounts it anew for each message): who takes reports is asked afresh, and a
  // silence is said after a while
  const server = untrack(() => reporting.server);
  reportKeep = !!$account?.cloud;
  reportTakers.of(server).set(null);
  reportWaiting = setTimeout(() => (reportNoAnswer = true), REPORT_NO_ANSWER_MS);
  invoke("report_takers_get", { server }).catch((e) => addNotification(`Could not ask who takes reports: ${e}`, "error"));
  onDestroy(() => clearTimeout(reportWaiting));

  /** Who may get this report: the writer never. */
  const reportList = $derived(reporting ? takersFor($reportTakers ?? [], reporting.writer) : []);
  /** Who it goes to as the dialog stands. */
  const reportTo = $derived(reportList.filter((t) => !reportOff.includes(t.name) && (t.user_id !== null || reportKeep)));
  /** A room's pseudonym is what they would see, and nothing can be kept under one. */
  const underPseudonym = $derived($channels.some((c) => c.anonymous && c.channel_id === $currentChannelId));

  function toggleTaker(name: string, on: boolean) {
    reportOff = on ? reportOff.filter((n) => n !== name) : [...reportOff, name];
  }

  async function sendReport() {
    const r = reporting;
    if (!r) return;
    const to = reportTo;
    const fwd = reportMark(r.m, r.channel, reportWhy);
    // Words only: no `forward_file`, so the relay files nothing under this conversation
    const what = reportFile ? r : { ...r, m: { ...r.m, file: undefined } };
    onclose();
    // Before it goes, since going takes a while, and taken back if none of it went
    const { username: writer, id } = r.m;
    if (id) noteReported(r.server, writer, id, true);
    const sent: string[] = [];
    for (const [i, t] of to.entries()) {
      if (i > 0) await new Promise((done) => setTimeout(done, REPORT_GAP_MS));
      // Someone in a hidden channel is on no list here, so this is the only place
      // that says who they are. The row comes first: it is where the copy is filed.
      const dm = t.user_id !== null ? { peer: t.user_id, name: t.name } : { peer: ensureAwayDm(r.server, t.name, t.account!), name: t.name, away: t.account! };
      if (await copyTo(what, { server: r.server, dm }, fwd, true, onSlowPost)) sent.push(shortName(t.name));
    }
    if (sent.length > 0) addNotification(`Report sent to ${sent.join(", ")}`, "info", 4000);
    else if (id) noteReported(r.server, writer, id, false);
  }
</script>

<ChatDialog label="Report message" kind="report-dialog" {onclose}>
  {@const m = reporting.m}
    <span class="link-title">Report this message</span>
    <p class="forward-quote"><strong>{shortName(m.username)}</strong> {quote}</p>
    {#if $reportTakers === null}
      <p class="ttl-note report-asking">
        {reportNoAnswer ? "The server did not answer. Try again in a minute." : "Asking who takes reports…"}
      </p>
    {:else if reportList.length === 0}
      <p class="ttl-note report-none">Nobody takes reports on this server right now</p>
    {:else}
      <ul class="forward-list report-takers">
        {#each reportList as t (t.name)}
          <li>
            <label class="report-taker">
              <input type="checkbox" checked={!reportOff.includes(t.name)} onchange={(e) => toggleTaker(t.name, e.currentTarget.checked)} />
              <span>{shortName(t.name)}</span>
              {#if t.user_id === null}<span class="forward-why report-away">away</span>{/if}
            </label>
          </li>
        {/each}
      </ul>
      <textarea
        class="link-input report-why"
        aria-label="Why you report this (optional)"
        placeholder="Why (optional)"
        maxlength={MAX_REPORT_WHY}
        rows="2"
        bind:value={reportWhy}
      ></textarea>
      {#if reportList.some((t) => t.user_id === null)}
        <label class="report-taker report-keep">
          <input type="checkbox" bind:checked={reportKeep} />
          <span>Keep it on the server, sealed, until they are back</span>
        </label>
      {/if}
      {#if m.file}
        <label class="report-taker report-file">
          <input type="checkbox" bind:checked={reportFile} />
          <span>Send the file too. The server can then see which conversation it came from. Untick this to send the words only.</span>
        </label>
      {/if}
      {#if underPseudonym}
        <p class="ttl-note report-pseudonym">You stand under a pseudonym here. It goes only to those online, and they see that name.</p>
      {/if}
      <p class="ttl-note report-note">
        They will see {underPseudonym ? "your pseudonym" : "your name"} and this message as you have it. The server sees that you wrote to them, not what.
      </p>
      {#if $myRestriction?.direct}
        <p class="ttl-note report-held">New members cannot send direct messages on this server yet, and a report is one.</p>
      {/if}
    {/if}
    <div class="link-actions">
      {#if reportList.length > 0 && $reportTakers !== null}
        <button class="link-copy-btn report-send" disabled={reportTo.length === 0 || !!$myRestriction?.direct} onclick={sendReport}>Send report</button>
      {/if}
      <button class="link-close-btn" onclick={onclose}>Cancel</button>
    </div>
</ChatDialog>

<style>
  .report-taker {
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: var(--hit);
    padding: 0 10px;
    font-size: var(--fs-body);
    color: var(--text-primary);
    cursor: pointer;
  }

  .report-why {
    resize: vertical;
    font-family: inherit;
  }

  .report-send:disabled {
    opacity: 0.5;
    cursor: default;
  }
</style>
