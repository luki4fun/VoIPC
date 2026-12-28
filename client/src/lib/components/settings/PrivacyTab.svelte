<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import {
    inputDevice,
    outputDevice,
    volume,
    inputGain,
    pttKey,
    muteKey,
    deafenKey,
    chatHistoryDisabled,
    chatHistoryLater,
    pttHoldMode,
    noiseSuppression,
    rememberConnection,
    lastHost,
    lastPort,
    lastUsername,
    lastAcceptSelfSigned,
    autoConnect,
    soundSettings,
    defaultSoundSettings,
    savedServers,
    type AppConfig,
    shareChannelHistory,
    helpHoldKeys,
    maxConversations,
  } from "../../stores/settings.js";
  import { voiceMode, vadThreshold } from "../../stores/voice.js";
  import {
    connectionState,
    isTransmitting,
    setSelfDeafened,
    setSelfMuted,
    serverAddress,
    serverKey,
  } from "../../stores/connection.js";
  import { chatUnlocked, joinedTextChannelIds } from "../../stores/chat-state.js";
  import { clearAllHistory } from "../../stores/chat-purge.js";
  import { setQuietMode, setWholeHere } from "../../stores/quiet.js";
  import { marksChannel, type QuietMode } from "../../follow-rules.js";
  import { confirmAction } from "../../stores/confirm.js";
  import { addNotification } from "../../stores/notifications.js";
  import { isAndroidApp, isWeb } from "../../stores/platform.js";
  import { olderRelay } from "../../stores/relay.js";
  import { livePath, moves } from "../../relay-rules.js";
  import { mineLine } from "../../archive-rules.js";
  import { importedMine, importedMineAsk } from "../../stores/imported.js";
  import { serverName } from "../../stores/servers.js";
  import { channels } from "../../stores/channels.js";
  import { account, shareRight } from "../../stores/account.js";
  import { shareReachLine } from "../../history-rules.js";
  import { blocked, unblock } from "../../stores/blocks.js";
  import { shortName } from "../../username.js";
  import { uiPrefs } from "../../stores/ui-prefs.js";
  import { networkKnown } from "../../stores/emotes.js";
  import { importedCount } from "../../stores/imported.js";
  import { forgetOnThisDevice } from "../../forget-account.js";
  // Settings, Privacy & data tab: quiet mode, what this device and the servers keep, history
  // sharing, and forgetting or resetting it all.

  // The accounts this device signs in to without a password (1.0 audit H5-12)
  let remembered = $state<{ server: string; name: string }[]>([]);

  const loadRemembered = () =>
    invoke<{ server: string; name: string }[]>("account_devices").then((list) => (remembered = list), () => (remembered = []));
  // Asked each time the tab opens: it mounts with the tab (the panel asked on `activeTab === "privacy"`)
  $effect(() => {
    void loadRemembered();
  });

  // Quiet mode on the server on screen, and what it can pick from
  const quietNow = $derived($uiPrefs.quiet_mode[serverKey($serverAddress)] ?? { mode: "off" as QuietMode, whole: [] });

  const followedHere = $derived($channels.filter((c) => c.text && $joinedTextChannelIds.has(c.channel_id)));

  // What came from Discord that this account wrote, for the server on screen
  // (the tab is open while it is mounted: the panel's `activeTab === "privacy"`)
  const askMine = $derived(!!$account && moves($olderRelay?.protocol ?? null) && $connectionState === "connected");
  $effect(() => {
    if (askMine) importedCount($serverAddress);
  });

  async function deleteAllMine() {
    const server = $serverAddress;
    const yes = await confirmAction({
      title: "Delete all your posts imported from Discord?",
      body: "They go from this server for good, and a later import does not bring them back. Discord still has its own copies.",
      confirm: "Delete them",
      danger: true,
    });
    if (yes) importedMineAsk(server, "Delete", "Everything");
  }

  async function forgetRemembered(list: { server: string; name: string }[]) {
    for (const d of list) await forgetOnThisDevice(d.server, d.name).catch(() => {});
    await loadRemembered();
  }

  async function clearHistory() {
    const ok = await confirmAction({
      title: "Clear all chat history?",
      body:
        "Every channel and every direct conversation, on every server, is removed from this " +
        "device, with the copy of the history an update kept for an older VoIPC. Copies a server " +
        "keeps for your account are not touched. This cannot be undone.",
      confirm: "Clear all history",
      danger: true,
    });
    if (!ok) return;
    const failure = await clearAllHistory();
    if (failure) {
      addNotification(
        `The chat is cleared from this window, but the saved history on this device could not be removed: ${failure}`,
        "error",
      );
    } else {
      addNotification("Chat history cleared", "info");
    }
  }

  async function resetConfig() {
    const ok = await confirmAction({
      title: "Reset all settings?",
      body:
        "Every setting on this device goes back to its default: devices and volumes, push to " +
        "talk and hotkeys, voice mode and noise suppression, sounds, and the remembered " +
        "connection. Chat history is not touched.",
      confirm: "Reset settings",
      danger: true,
    });
    if (!ok) return;
    try {
      await invoke("reset_config");
      pttHoldMode.set(true);
      volume.set(1.0);
      inputGain.set(1.0);
      muteKey.set("");
      deafenKey.set("");
      chatHistoryDisabled.set(false);
      inputDevice.set("");
      outputDevice.set("");
      voiceMode.set("ptt");
      // These defaults differ by host: take what the reset wrote
      const fresh = await invoke<AppConfig>("load_config");
      vadThreshold.set(fresh.vad_threshold_db);
      pttKey.set(fresh.ptt_key);
      rememberConnection.set(fresh.remember_connection);
      noiseSuppression.set(true);
      // The backend closed the microphone (the default mode is push-to-talk)
      // and told every server about the mute and deafen: our own rows follow.
      isTransmitting.set(false);
      setSelfMuted(false);
      setSelfDeafened(false);
      lastHost.set("localhost");
      lastPort.set(9987);
      lastUsername.set("");
      lastAcceptSelfSigned.set(false);
      soundSettings.set(defaultSoundSettings());
      autoConnect.set(false);
      addNotification("Settings reset to defaults", "info");
    } catch (e) {
      console.error("Failed to reset config:", e);
      addNotification(`Failed to reset settings: ${e}`, "error");
    }
  }

  // Where the switch does nothing, among the servers that have said
  const shareRights = shareRight.all();

  const accounts = account.all();

  const shareReach = $derived(
    shareReachLine(
      [...$shareRights].map(([id, may]) => ({
        name: serverName(id, $savedServers),
        may,
        guest: !$accounts.get(id),
      })),
    ),
  );
</script>

<div class="section">
  <h4>Blocked people</h4>
  {#if $blocked.size === 0}
    <span class="toggle-hint">Nobody on this server. A person's menu blocks them.</span>
  {:else}
    {#each [...$blocked] as [key, label] (key)}
      <div class="device-row blocked-row">
        <span title={label}>{shortName(label)}</span>
        <button class="danger-btn btn btn-danger-outline" aria-label="Unblock {label}" onclick={() => void unblock($serverAddress, key, label)}>Unblock</button>
      </div>
    {/each}
  {/if}
  <span class="toggle-hint">
    For the server on screen. Their messages fold away, their direct messages, pokes and invites stay quiet, and you
    do not hear them in a call. Nothing changes in a channel where people go by pseudonyms. They are not told.
    {#if $account}
      Kept sealed in your account: the server can see that the list changed and about how long it is, never who is on it.
    {:else}
      Kept on this {isWeb ? "browser" : "device"} and never sent. A guest is only a name: a block falls on whoever
      uses that name next, and a guest can get past it with another.
    {/if}
  </span>
</div>

{#if askMine && ($importedMine.rows !== null || $importedMine.refused)}
  <div class="section imported-mine">
    <h4>Imported from Discord</h4>
    {#if $importedMine.rows !== null}
      <span class="toggle-hint">{mineLine($importedMine.rows)}</span>
      {#if $importedMine.rows > 0}
        <div class="device-row imported-actions">
          <button class="btn btn-secondary imported-hide" onclick={() => importedMineAsk($serverAddress, "Hide", "Everything")}>Hide all</button>
          <button class="btn btn-secondary imported-show" onclick={() => importedMineAsk($serverAddress, "Show", "Everything")}>Show all</button>
          <button class="danger-btn btn btn-danger-outline imported-delete" onclick={deleteAllMine}>Delete all</button>
        </div>
        <span class="toggle-hint">Hidden, only you see them, and whoever runs this server still has them. Deleted, they are gone from it.</span>
      {/if}
    {:else}
      <span class="toggle-hint imported-refused">{$importedMine.refused}</span>
    {/if}
  </div>
{/if}

<div class="section">
  <h4>Remembered accounts</h4>
  {#if remembered.length === 0}
    <span class="toggle-hint">No account signs in here without its password.</span>
  {:else}
    {#each remembered as d (`${d.server}|${d.name}`)}
      <div class="device-row">
        <span>{d.name} on {d.server}</span>
        <button class="danger-btn btn btn-danger-outline" onclick={() => forgetRemembered([d])}>Forget</button>
      </div>
    {/each}
    {#if remembered.length > 1}
      <button class="danger-btn btn btn-danger-outline" onclick={() => forgetRemembered(remembered)}>Forget all</button>
    {/if}
    <span class="toggle-hint">Forgotten, an account needs its password again on this {isWeb ? "browser" : "device"}, or its recovery key if it has no password.</span>
  {/if}
  {#if !isWeb && !$chatUnlocked}
    <span class="toggle-hint">
      Accounts are remembered in the saved chat history. It is not open now, so what this device remembers from now on
      is gone when VoIPC closes.
    </span>
  {/if}
</div>

<div class="section">
  <h4>Data</h4>
  {#if !isWeb}
  <label class="toggle-row">
    <input
      type="checkbox"
      checked={!$chatHistoryDisabled}
      onchange={(e) => {
        const enabled = (e.target as HTMLInputElement).checked;
        chatHistoryDisabled.set(!enabled);
        invoke("set_chat_history_disabled", { disabled: !enabled }).catch((err: any) => {
          addNotification(`Failed to save setting: ${err}`, "error");
        });
      }}
    />
    <span class="toggle-label">Save chat history (encrypted)</span>
    <span class="toggle-hint">
      {$chatHistoryDisabled
        ? "Off — chat is kept in memory only and lost on exit"
        : $chatHistoryLater
          ? "Not opened this session — chat is kept in memory until the next start asks for the password"
          : "Saved on this device, encrypted with your password"}
    </span>
  </label>
  {/if}
  <label class="toggle-row">
    <input
      type="checkbox"
      checked={$shareChannelHistory}
      onchange={(e) => {
        const enabled = (e.target as HTMLInputElement).checked;
        shareChannelHistory.set(enabled);
        invoke("set_config_bool", { key: "share_channel_history", value: enabled }).catch((err: any) => {
          addNotification(`Failed to save setting: ${err}`, "error");
        });
        // The people here see who would answer them, so say so now
        // rather than at the next connect.
        invoke("set_history_sharing", { enabled }).catch(() => {
          // Not connected: it goes out with the next connection
        });
      }}
    />
    <span class="toggle-label">Share recent channel chat with newcomers</span>
    <span class="toggle-hint">
      Off until you turn it on, on this device. Someone joining a channel you are in can ask your app for its recent messages there, which they see as your word, and can read what you kept there before they joined. End-to-end encrypted to that person. The others there can see you are worth asking. What you already gave stays given.
    </span>
    {#if shareReach}
      <span class="toggle-hint share-reach">{shareReach}</span>
    {/if}
  </label>
  {#if !isWeb && !isAndroidApp}
  <label class="toggle-row">
    <input
      type="checkbox"
      checked={$helpHoldKeys}
      onchange={(e) => {
        const enabled = (e.target as HTMLInputElement).checked;
        helpHoldKeys.set(enabled);
        invoke("set_config_bool", { key: "help_hold_keys", value: enabled }).catch((err: any) => {
          addNotification(`Failed to save setting: ${err}`, "error");
        });
        invoke("set_help_hold_keys", { enabled }).catch(() => {});
      }}
    />
    <span class="toggle-label">Help hold keys for text channels</span>
    <span class="toggle-hint">
      Your app keeps the keys of text channels you are in and gives them to new members, so the channels work while others are offline. Voice rooms always share this among the people in them.
    </span>
  </label>
  {/if}
  {#if $connectionState === "connected" && livePath($olderRelay?.protocol ?? null)}
    <div class="ptt-config quiet-mode">
      <span class="hotkey-label">Quiet mode on this server</span>
      <select aria-label="Quiet mode on this server" value={quietNow.mode} onchange={(e) => setQuietMode($serverAddress, (e.target as HTMLSelectElement).value as QuietMode)}>
        <option value="off">Off</option>
        {#if networkKnown() || quietNow.mode === "mobile"}<option value="mobile">On mobile data</option>{/if}
        <option value="always">Always</option>
      </select>
    </div>
    <span class="toggle-hint">
      Only the channels you pick arrive here. The others show a ring when someone wrote, and you hear no mention from them until you open them. The server can see which ones you picked and when you open another. Direct messages still arrive.
    </span>
    {#if quietNow.mode !== "off"}
      <div class="quiet-picks" role="group" aria-label="Channels that arrive here">
        {#each followedHere as channel (channel.channel_id)}
          <label class="toggle-row">
            <input type="checkbox" checked={marksChannel(quietNow.whole, channel)} onchange={(e) => setWholeHere($serverAddress, channel, (e.target as HTMLInputElement).checked)} />
            <span class="toggle-label">#{channel.name}</span>
          </label>
        {/each}
      </div>
    {/if}
  {/if}
  <div class="ptt-config">
    <span class="hotkey-label">Conversations kept</span>
    <input
      class="sdk-input"
      type="number"
      min="0"
      max="100000"
      value={$maxConversations}
      onchange={(e) => {
        const raw = Number((e.target as HTMLInputElement).value);
        const value = Number.isFinite(raw) ? Math.max(0, Math.min(100000, Math.floor(raw))) : 1000;
        maxConversations.set(value);
        (e.target as HTMLInputElement).value = String(value);
        invoke("set_config_u32", { key: "max_conversations", value }).catch((err: any) => {
          addNotification(`Failed to save setting: ${err}`, "error");
        });
      }}
    />
  </div>
  <span class="toggle-hint">
    Channels and people together, across every server. The oldest beyond this are dropped
    the next time chat is saved. 0 keeps all of them — each conversation is capped at 500
    messages either way, so this is about how much is written out at once, not how far back
    any one conversation goes.
  </span>
  <div class="btn-row">
    <button class="danger-btn btn btn-danger-outline" onclick={clearHistory}>Clear all chat history…</button>
    <button class="danger-btn btn btn-danger-outline" onclick={resetConfig}>Reset all settings…</button>
  </div>
</div>

<style>
  .device-row.imported-actions {
    justify-content: flex-start;
    gap: var(--sp-2);
  }

  /* Room for the select's focus ring: on a phone it touched the text above and below, and
     its ring covered both (device pass) */

  .quiet-mode {
    margin: 8px 0 6px;
  }

  .quiet-picks {
    margin-top: 6px;
  }

  .btn-row {
    display: flex;
    gap: 8px;
  }

  .device-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    margin-bottom: 6px;
    font-size: var(--fs-body);
  }
</style>
