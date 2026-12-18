<script lang="ts">
  import FileManager from "../FileManager.svelte";
  import { LINUX_APP, playsMedia } from "../../media.js";
  import { uiPrefs, updateUiPrefs } from "../../stores/ui-prefs.js";
  // Settings, Files tab: playing media in the app, and the files this device keeps (FileManager).

  let { onclose }: { onclose: () => void } = $props();
</script>

<div class="section">
  <label class="toggle-row">
    <input
      type="checkbox"
      checked={playsMedia($uiPrefs)}
      onchange={(e) => updateUiPrefs((p) => (p.play_media = (e.target as HTMLInputElement).checked))}
    />
    <span class="toggle-label">Play videos and sounds in VoIPC</span>
    <span class="toggle-hint">
      Through this system's own video and sound decoders, after you press Load.
      {#if LINUX_APP}Off by default here: on Linux they run outside any sandbox.{/if}
      Pictures are always made safe before they are shown.
    </span>
  </label>
</div>
<FileManager {onclose} />
