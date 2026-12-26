// Persistent config: what the settings dialog reads and writes.
// Each entry mirrors the Tauri command of the same name.

import { audio } from "../audio";
import { getConfig, resetConfig, storageTrouble, updateConfig } from "../config";
import { allSessions } from "../sessions";
import type { SavedServer } from "../../../lib/stores/settings";
import { bool, fail, str, u32 } from "./args";
import type { Handler } from "./args";

/** JS KeyboardEvent.code values accepted as hotkeys (commands.rs is_valid_key_code). */
const VALID_KEY_CODES = new Set<string>([
  "Space", "Tab", "Escape", "CapsLock",
  ..."ABCDEFGHIJKLMNOPQRSTUVWXYZ".split("").map((c) => `Key${c}`),
  ..."0123456789".split("").map((d) => `Digit${d}`),
  ...Array.from({ length: 12 }, (_, i) => `F${i + 1}`),
  "ShiftLeft", "ShiftRight", "ControlLeft", "ControlRight", "AltLeft", "AltRight",
  "Backquote", "Minus", "Equal", "BracketLeft", "BracketRight", "Backslash",
  "Semicolon", "Quote", "Comma", "Period", "Slash",
]);

/** commands.rs parse_ptt_binding: "Ctrl+Space" / "KeyV" must name a supported key. */
function isValidBinding(binding: string): boolean {
  let code = "";
  for (const part of binding.split("+")) {
    if (part !== "Ctrl" && part !== "Alt" && part !== "Shift") code = part;
  }
  return VALID_KEY_CODES.has(code);
}

/** set_mute_key / set_deafen_key: empty string unbinds. */
function setToggleKey(field: "mute_key" | "deafen_key", keyCode: unknown): void {
  const binding = str(keyCode, "keyCode");
  if (binding !== "" && !isValidBinding(binding)) fail(`Unsupported key binding: ${binding}`);
  updateConfig((c) => {
    c[field] = binding === "" ? null : binding;
  });
}

export const configCommands: Record<string, Handler> = {
  load_config: () => {
    const config = getConfig();
    audio.applySettings(config);
    return structuredClone(config);
  },
  storage_trouble: () => storageTrouble(),
  save_connection_info: ({ host, port, username, acceptSelfSigned, remember }) => {
    const keep = bool(remember, "remember");
    const entry = keep
      ? {
          host: str(host, "host"),
          port: u32(port, "port"),
          username: str(username, "username"),
          accept_self_signed: bool(acceptSelfSigned, "acceptSelfSigned"),
        }
      : null;
    updateConfig((c) => {
      c.remember_connection = keep;
      c.last_host = entry?.host ?? null;
      c.last_port = entry?.port ?? null;
      c.last_username = entry?.username ?? null;
      c.last_accept_self_signed = entry?.accept_self_signed ?? null;
    });
  },
  save_server: ({ name, host, port, username, acceptSelfSigned, account }) => {
    const entry: SavedServer = {
      name: str(name, "name"),
      host: str(host, "host"),
      port: u32(port, "port"),
      username: str(username, "username"),
      accept_self_signed: bool(acceptSelfSigned, "acceptSelfSigned"),
      account: account === true,
    };
    updateConfig((c) => {
      const i = c.saved_servers.findIndex((s) => s.host === entry.host && s.port === entry.port);
      if (i >= 0) c.saved_servers[i] = entry;
      else c.saved_servers.push(entry);
    });
    return structuredClone(getConfig().saved_servers);
  },
  remove_server: ({ host, port }) => {
    const h = str(host, "host");
    const p = u32(port, "port");
    updateConfig((c) => {
      c.saved_servers = c.saved_servers.filter((s) => !(s.host === h && s.port === p));
    });
    return structuredClone(getConfig().saved_servers);
  },
  // The servers open right now, reconnected on the next start. Entries arrive
  // in the stored shape (snake_case), unlike save_server's arguments.
  save_open_servers: ({ servers }) => {
    if (!Array.isArray(servers)) fail("invalid servers");
    const list = servers.map((v: unknown): SavedServer => {
      if (v === null || typeof v !== "object") fail("invalid servers");
      const s = v as Record<string, unknown>;
      return {
        name: str(s.name, "name"),
        host: str(s.host, "host"),
        port: u32(s.port, "port"),
        username: str(s.username, "username"),
        accept_self_signed: bool(s.accept_self_signed, "accept_self_signed"),
        account: s.account === true,
      };
    });
    updateConfig((c) => {
      c.open_servers = list;
    });
  },
  reset_config: async () => {
    // The microphone closes first, as on the desktop (commands.rs `reset_config`): the default
    // mode is push-to-talk, and a capture left running under it sends every frame (dive 6 F1)
    await audio.stopTransmit();
    const [wasMuted, wasDeafened] = [audio.muted, audio.deafened];
    resetConfig();
    audio.applySettings(getConfig());
    // Every server hears the mute and deafen the reset cleared, as the desktop tells them
    // (review D-P1): else others go on seeing the user muted while they are not
    for (const s of allSessions()) {
      if (audio.muted !== wasMuted) s.sendControl({ SetMuted: { muted: audio.muted } });
      if (audio.deafened !== wasDeafened) s.sendControl({ SetDeafened: { deafened: audio.deafened } });
    }
  },
  // The appearance blob, stored verbatim. Same contract as set_ui_prefs in
  // commands.rs, including refusing anything that is not an object.
  set_ui_prefs: ({ prefs }) => {
    if (prefs === null || typeof prefs !== "object" || Array.isArray(prefs)) {
      fail("ui_prefs must be an object");
    }
    updateConfig((c) => {
      c.ui_prefs = prefs as Record<string, unknown>;
    });
  },
  // "Help hold keys", live on every open connection (the browser keeps no switch of it)
  set_help_hold_keys: ({ enabled }) => {
    const on = bool(enabled, "enabled");
    for (const s of allSessions()) s.gk.setVolunteer(on);
  },
  set_config_bool: ({ key, value }) => {
    const enabled = bool(value, "value");
    updateConfig((c) => {
      switch (key) {
        case "auto_connect":
          c.auto_connect = enabled;
          break;
        case "remember_connection":
          c.remember_connection = enabled;
          break;
        case "share_channel_history":
          c.share_channel_history = enabled;
          break;
        case "share_off_notice":
          c.share_off_notice = enabled;
          break;
        default:
          fail(`Unknown config key: ${key}`);
      }
    });
  },
  set_config_u32: ({ key, value }) => {
    const n = u32(value, "value");
    updateConfig((c) => {
      switch (key) {
        case "max_conversations":
          c.max_conversations = n;
          break;
        default:
          fail(`Unknown config key: ${key}`);
      }
    });
  },
  set_ptt_key: ({ keyCode }) => {
    const binding = str(keyCode, "keyCode");
    if (!isValidBinding(binding)) fail(`Unsupported key binding: ${binding}`);
    updateConfig((c) => {
      c.ptt_key = binding;
    });
  },
  set_mute_key: ({ keyCode }) => setToggleKey("mute_key", keyCode),
  set_deafen_key: ({ keyCode }) => setToggleKey("deafen_key", keyCode),
  set_ptt_hold_mode: ({ holdMode }) => {
    const value = bool(holdMode, "holdMode");
    updateConfig((c) => {
      c.ptt_hold_mode = value;
    });
  },
  // The keys work in this page only, which is no fault to report
  global_keys_problem: () => null,
  // Browser certificate trust applies; there is no TOFU pin to forget.
  forget_server_pin: () => true,
};
