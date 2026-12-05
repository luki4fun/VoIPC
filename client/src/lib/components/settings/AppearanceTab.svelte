<script lang="ts">
  import { roving } from "../../actions/roving.js";
  import PaletteEditor from "../PaletteEditor.svelte";
  import LayoutPreview from "../LayoutPreview.svelte";
  import { uiPrefs, updateUiPrefs } from "../../stores/ui-prefs.js";
  import { reducedMotion } from "../../stores/emotes.js";
  import { CHAT_FONT_MAX, CHAT_FONT_MIN, ZOOM_MAX, ZOOM_MIN, defaultUiPrefs } from "../../ui-prefs.js";
  // Settings, Appearance tab: layout, theme, how messages show, zoom, and putting it all back.

  /** A touch screen: nothing is ever under its pointer. */
  const coarsePointer = typeof matchMedia === "function" && matchMedia("(pointer: coarse)").matches;

  /** Everything on this tab, back to defaults — but not which layout they chose,
   *  and not the fact that they were asked. Those are answers, not decoration. */
  function resetAppearance() {
    updateUiPrefs((p) => {
      const d = defaultUiPrefs();
      p.palette = d.palette;
      p.palette_overrides = {};
      p.density = d.density;
      p.chat_font_size = d.chat_font_size;
      p.group_threads = d.group_threads;
      p.dm_previews = d.dm_previews;
      p.zoom = d.zoom;
      p.panels = d.panels;
    });
  }
</script>

<div class="section">
  <h4>Layout</h4>
  <div class="layout-choices" role="radiogroup" aria-label="Layout" use:roving>
    {#each ["modern", "stage"] as const as id (id)}
      <LayoutPreview
        layout={id}
        selected={$uiPrefs.layout === id}
        onpick={() => updateUiPrefs((p) => (p.layout = id))}
      />
    {/each}
  </div>
</div>

<div class="section">
  <h4>Theme</h4>
  <PaletteEditor />
</div>

<div class="section">
  <h4>Messages</h4>
  <label class="toggle-row">
    <input
      type="checkbox"
      checked={$uiPrefs.density === "compact"}
      onchange={(e) =>
        updateUiPrefs((p) => {
          p.density = (e.target as HTMLInputElement).checked ? "compact" : "cosy";
        })}
    />
    <span class="toggle-label">Compact message list</span>
    <span class="toggle-hint">
      Takes the air out from between messages. The grouping is the same either way.
    </span>
  </label>
  <label class="toggle-row">
    <input
      type="checkbox"
      checked={$uiPrefs.group_threads}
      onchange={(e) =>
        updateUiPrefs((p) => {
          p.group_threads = (e.target as HTMLInputElement).checked;
        })}
    />
    <span class="toggle-label">Group busy replies into threads</span>
    <span class="toggle-hint">
      When a message draws three replies from two people or more, they move under it into a thread.
      Replies sent into a thread go there either way.
    </span>
  </label>
  <label class="toggle-row">
    <input
      type="checkbox"
      checked={$uiPrefs.dm_previews}
      onchange={(e) =>
        updateUiPrefs((p) => {
          p.dm_previews = (e.target as HTMLInputElement).checked;
        })}
    />
    <span class="toggle-label">Show the last message under each direct conversation</span>
    <span class="toggle-hint">
      With how long ago it was written. Anyone who sees your screen sees it too. A message with a timer
      never shows there.
    </span>
  </label>
  <label class="toggle-row">
    <input
      type="checkbox"
      checked={$uiPrefs.show_stickers}
      onchange={(e) => updateUiPrefs((p) => (p.show_stickers = (e.target as HTMLInputElement).checked))}
    />
    <span class="toggle-label">Show stickers</span>
    <span class="toggle-hint">Off, a sticker someone sends shows as its name.</span>
  </label>
  <h4 class="sub-heading">Moving emotes and stickers</h4>
  <!-- The system's "less motion" wins (Emote.svelte); a touch screen has no pointer to hover -->
  <select
    value={$reducedMotion ? "never" : $uiPrefs.animate_emotes}
    aria-label="Moving emotes and stickers"
    aria-describedby={$reducedMotion ? "motion-hint" : undefined}
    disabled={$reducedMotion}
    onchange={(e) => updateUiPrefs((p) => (p.animate_emotes = (e.target as HTMLSelectElement).value as "always" | "hover" | "never"))}
  >
    <option value="always">Always move</option>
    {#if !coarsePointer || $uiPrefs.animate_emotes === "hover"}
      <option value="hover">Move under the pointer</option>
    {/if}
    <option value="never">Never move</option>
  </select>
  {#if $reducedMotion}
    <span class="toggle-hint" id="motion-hint">Your system asks for less motion, so none of them move.</span>
  {:else}
    <span class="toggle-hint">Pictures posted in chat follow this too: "Never" shows their first frame.</span>
  {/if}
  <label class="slider-row">
    <span>Chat text size: {$uiPrefs.chat_font_size}px</span>
    <input
      type="range"
      min={CHAT_FONT_MIN}
      max={CHAT_FONT_MAX}
      step="1"
      value={$uiPrefs.chat_font_size}
      oninput={(e) =>
        updateUiPrefs((p) => {
          p.chat_font_size = Number((e.target as HTMLInputElement).value);
        })}
    />
  </label>
</div>

<div class="section">
  <h4>Zoom</h4>
  <label class="slider-row">
    <span>Interface scale: {Math.round($uiPrefs.zoom * 100)}%</span>
    <input
      type="range"
      min={ZOOM_MIN * 100}
      max={ZOOM_MAX * 100}
      step="5"
      value={Math.round($uiPrefs.zoom * 100)}
      oninput={(e) =>
        updateUiPrefs((p) => {
          p.zoom = Number((e.target as HTMLInputElement).value) / 100;
        })}
    />
  </label>
</div>

<div class="section">
  <h4>Reset</h4>
  <button class="danger-btn btn btn-danger-outline" onclick={resetAppearance}>
    Reset appearance to defaults
  </button>
  <span class="danger-hint">
    Palette, colours, text size, zoom and panel sizes. Nothing else is touched.
  </span>
</div>

<style>
  /* Appearance tab */

  .layout-choices {
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
  }

  .danger-hint {
    display: block;
    margin-top: 6px;
    font-size: var(--fs-micro);
    line-height: 1.4;
    color: var(--text-secondary);
  }

  .slider-row {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin-top: 10px;
    font-size: var(--fs-body);
    color: var(--text-secondary);
  }
</style>
