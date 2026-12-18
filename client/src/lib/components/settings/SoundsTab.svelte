<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { soundSettings, type SoundSettings } from "../../stores/settings.js";
  import { addNotification } from "../../stores/notifications.js";
  import { isWeb } from "../../stores/platform.js";
  import Icon from "../Icons.svelte";
  // Settings, Sounds & alerts tab: which events play a sound, from which file, and (in a browser)
  // the permission for notifications. The panel keeps that permission: its tab list reads it too.

  let { notifyPermission, askNotifyPermission }: { notifyPermission: NotificationPermission; askNotifyPermission: () => Promise<void> } = $props();

  const soundEvents: { key: keyof SoundSettings; label: string; description: string }[] = [
    { key: "channel_switch", label: "Channel switch", description: "When you switch to a different channel" },
    { key: "user_joined", label: "User joined", description: "When someone joins your current channel" },
    { key: "user_left", label: "User left", description: "When someone leaves your current channel" },
    { key: "disconnected", label: "Disconnected", description: "When you lose connection or disconnect" },
    { key: "direct_message", label: "Direct message", description: "When you receive a direct message" },
    { key: "channel_message", label: "Channel message", description: "When a message is posted in another channel" },
    { key: "poke", label: "Poke", description: "When another user pokes you" },
  ];

  async function saveSoundSettings(settings: SoundSettings) {
    soundSettings.set(settings);
    try {
      await invoke("set_sound_settings", { settings });
    } catch (e) {
      console.error("Failed to save sound settings:", e);
      addNotification(`Failed to save sound settings: ${e}`, "error");
    }
  }

  function toggleSoundEnabled(key: keyof SoundSettings) {
    const current = $soundSettings;
    const entry = current[key];
    saveSoundSettings({ ...current, [key]: { ...entry, enabled: !entry.enabled } });
  }

  async function browseSoundFile(key: keyof SoundSettings) {
    try {
      const path = await invoke<string | null>("browse_sound_file");
      if (path) {
        const current = $soundSettings;
        saveSoundSettings({ ...current, [key]: { ...current[key], path } });
      }
    } catch (e) {
      console.error("Failed to browse sound file:", e);
    }
  }

  function clearSoundFile(key: keyof SoundSettings) {
    const current = $soundSettings;
    saveSoundSettings({ ...current, [key]: { ...current[key], path: null } });
  }

  async function previewSoundFile(path: string) {
    try {
      await invoke("preview_sound", { path });
    } catch (e) {
      console.error("Failed to preview sound:", e);
      addNotification(`Failed to play sound: ${e}`, "error");
    }
  }

  function fileNameFromPath(path: string): string {
    const parts = path.replace(/\\/g, "/").split("/");
    return parts[parts.length - 1] || path;
  }
</script>

{#if isWeb && notifyPermission === "default"}
  <div class="section">
    <h4>Notifications</h4>
    <button class="mic-test-btn" onclick={askNotifyPermission}>Allow notifications</button>
    <span class="toggle-hint">
      For direct messages while this tab is in the background. A browser asks only
      after a click, so it is asked here.
    </span>
  </div>
{/if}

<div class="sounds-list">
  {#each soundEvents as event}
    {@const entry = $soundSettings[event.key]}
    <div class="sound-card">
      <div class="sound-header">
        <label class="sound-toggle">
          <input
            type="checkbox"
            checked={entry.enabled}
            onchange={() => toggleSoundEnabled(event.key)}
          />
          <span class="sound-label">{event.label}</span>
        </label>
      </div>
      <span class="sound-desc">{event.description}</span>
      {#if isWeb}
        <!-- The browser has no files: a built-in tone per event; the
             web backend previews by event name -->
        <div class="sound-file-row">
          <span class="sound-path">Built-in tone</span>
          <button class="sound-btn" onclick={() => previewSoundFile(event.key)} title="Play">Play</button>
        </div>
      {:else}
        <div class="sound-file-row">
          <span class="sound-path" title={entry.path ?? ""}>
            {entry.path ? fileNameFromPath(entry.path) : "No file selected"}
          </span>
          <button class="sound-btn" onclick={() => browseSoundFile(event.key)} title="Browse">Browse</button>
          {#if entry.path}
            <button class="sound-btn" onclick={() => previewSoundFile(entry.path!)} title="Play">Play</button>
            <button class="sound-btn clear" onclick={() => clearSoundFile(event.key)} title="Clear"><Icon name="close" size={14} /></button>
          {/if}
        </div>
      {/if}
    </div>
  {/each}
</div>

<style>
  /* Sounds tab */

  .sounds-list {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .sound-card {
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 12px;
  }

  .sound-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }

  .sound-toggle {
    display: flex;
    align-items: center;
    gap: 8px;
    cursor: pointer;
  }

  .sound-label {
    font-size: var(--fs-md);
    font-weight: 500;
    color: var(--text-primary);
  }

  .sound-desc {
    display: block;
    font-size: var(--fs-micro);
    color: var(--text-secondary);
    margin: 4px 0 8px 0;
  }

  .sound-file-row {
    display: flex;
    align-items: center;
    gap: 6px;
  }

  .sound-path {
    flex: 1;
    font-size: var(--fs-sm);
    color: var(--text-secondary);
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: 3px;
    padding: 4px 8px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .sound-btn {
    background: var(--bg-secondary);
    color: var(--text-secondary);
    border: 1px solid var(--border);
    padding: 4px 10px;
    font-size: var(--fs-micro);
    border-radius: 3px;
    cursor: pointer;
    white-space: nowrap;
  }

  .sound-btn:hover {
    color: var(--text-primary);
    border-color: var(--text-secondary);
  }

  .sound-btn.clear {
    color: var(--danger);
    border-color: var(--danger);
    padding: 4px 8px;
  }

  .sound-btn.clear:hover {
    background: var(--danger);
    color: var(--on-danger);
  }
</style>
