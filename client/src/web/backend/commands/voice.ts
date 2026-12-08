// Voice: transmitting, mute and deafen, devices, effects, mic and output tests.
// Each entry mirrors the Tauri command of the same name.

import { audio } from "../audio";
import { updateConfig } from "../config";
import { allSessions } from "../sessions";
import { FX_NONE, effectFromId } from "../worklets/mixer-worklet.js";
import { bool, fail, num, proximityMode, str, u32, voice } from "./args";
import type { Handler } from "./args";

function clamp(v: number, lo: number, hi: number): number {
  return Math.min(hi, Math.max(lo, v));
}

/** A position in metres: [x, y, z], or null to remove a placement. */
function position(v: unknown, name: string): [number, number, number] | null {
  if (v == null) return null;
  if (!Array.isArray(v) || v.length !== 3) fail(`invalid ${name}`);
  const [x, y, z] = v.map((c) => num(c, name));
  return [x, y, z];
}

/**
 * A lane's effect id: any preset, plus "none". The preset table is the single
 * source of truth on both sides, so adding a chain does not mean remembering
 * to widen a validator. For a web build this handler *is* the trust boundary,
 * not a mirror of the Rust one.
 */
function laneEffect(effect: unknown): string {
  const name = str(effect, "effect");
  if (name !== "none" && effectFromId(name) === FX_NONE) fail(`Unknown effect: ${name}`);
  return name;
}

export const voiceCommands: Record<string, Handler> = {
  start_transmit: async () => {
    const s = voice();
    if (s.channelId === 0) fail("Join a voice channel first");
    await audio.startTransmit();
  },
  // Never fails: whichever session transmits is the voice session, if any
  stop_transmit: () => audio.stopTransmit(),
  // Mute and deafen are one flag across servers, voice or not: every server
  // shows them next to our name.
  toggle_mute: async () => {
    const muted = await audio.toggleMute();
    for (const s of allSessions()) s.sendControl({ SetMuted: { muted } });
    updateConfig((c) => {
      c.muted = muted;
    });
    return muted;
  },
  toggle_deafen: async () => {
    const deafened = await audio.toggleDeafen();
    for (const s of allSessions()) s.sendControl({ SetDeafened: { deafened } });
    updateConfig((c) => {
      c.deafened = deafened;
    });
    return deafened;
  },
  toggle_noise_suppression: async () => {
    const enabled = await audio.toggleNoiseSuppression();
    updateConfig((c) => {
      c.noise_suppression = enabled;
    });
    return enabled;
  },
  set_input_gain: ({ gain }) => {
    const value = clamp(num(gain, "gain"), 0, 4);
    updateConfig((c) => {
      c.input_gain = value;
    });
    audio.setInputGain(value);
  },
  set_volume: ({ volume }) => {
    const value = clamp(num(volume, "volume"), 0, 1);
    updateConfig((c) => {
      c.volume = value;
    });
    audio.setVolume(value);
  },
  set_user_volume: ({ userId, volume }) => {
    voice();
    audio.mixer.setUserVolume(u32(userId, "userId"), clamp(num(volume, "volume"), 0, 2));
  },
  // A share's sound's own volume (row 5.7): not voice-bound, a page sets it before it watches
  set_share_volume: ({ volume }) => {
    audio.mixer.setShareVolume(clamp(num(volume, "volume"), 0, 2));
  },
  set_user_position: ({ userId, pos, range, volume, muffle, direct }) => {
    voice();
    audio.spatial.setUserPosition(u32(userId, "userId"), position(pos, "pos"), {
      range: range == null ? undefined : num(range, "range"),
      volume: volume == null ? undefined : num(volume, "volume"),
      muffle: muffle == null ? undefined : u32(muffle, "muffle"),
      direct: direct == null ? undefined : bool(direct, "direct"),
    });
  },
  set_own_position: ({ pos, fwd }) => {
    voice();
    const p = position(pos, "pos") ?? fail("invalid pos");
    let facing: [number, number] | undefined;
    if (fwd != null) {
      if (!Array.isArray(fwd) || fwd.length !== 2) fail("invalid fwd");
      facing = [num(fwd[0], "fwd"), num(fwd[1], "fwd")];
    }
    audio.spatial.setOwnPosition(p, facing);
  },
  set_position_sync: ({ enabled }) => {
    voice();
    audio.spatial.setPositionSync(bool(enabled, "enabled"));
  },
  clear_positions: () => {
    voice();
    audio.spatial.clearPositions();
  },
  // A browser page cannot host a socket, so the game SDK is desktop-only
  get_sdk_status: () => ({
    available: false,
    enabled: false,
    port: 0,
    origins: [],
    beaconAllowed: false,
    transmitAllowed: false,
    mumblelink: false,
  }),
  set_sdk_config: () => fail("The game SDK needs the desktop app"),
  set_spatial_setting: ({ key, value }) => {
    const enabled = bool(value, "value");
    const name = str(key, "key");
    if (name !== "spatial_audio" && name !== "screen_audio_spatial") {
      fail(`Unknown spatial setting: ${name}`);
    }
    updateConfig((c) => {
      if (name === "spatial_audio") c.spatial_audio = enabled;
      else c.screen_audio_spatial = enabled;
    });
    audio.spatial.setSpatialSetting(name, enabled);
  },
  get_user_volume: ({ userId }) => {
    voice();
    return audio.mixer.getUserVolume(u32(userId, "userId"));
  },
  // Audio effects. Validated here as well as in the Rust command: for a web
  // build this handler *is* the trust boundary, not a mirror of one.
  set_user_fx: ({ userId, effect, muffle, reverb, water }) => {
    voice();
    audio.mixer.setUserFx(
      u32(userId, "userId"),
      laneEffect(effect),
      clamp(num(muffle, "muffle"), 0, 10),
      clamp(num(reverb, "reverb"), 0, 10),
      clamp(num(water, "water"), 0, 10),
    );
  },
  get_source_levels: () => {
    voice();
    return audio.mixer.getSourceLevels();
  },
  get_user_fx: ({ userId }) => {
    voice();
    return audio.mixer.getUserFx(u32(userId, "userId"));
  },
  // Our own microphone's lane: the same four controls, the same validation.
  // No session needed: a preference, settable while disconnected, like the others.
  set_mic_fx: ({ effect, muffle, reverb, water }) => {
    const name = laneEffect(effect);
    const mu = clamp(num(muffle, "muffle"), 0, 10);
    const rv = clamp(num(reverb, "reverb"), 0, 10);
    const wt = clamp(num(water, "water"), 0, 10);
    updateConfig((c) => {
      c.mic_effect = name;
      c.mic_muffle = mu;
      c.mic_reverb = rv;
      c.mic_water = wt;
    });
    audio.setMicFx(name, mu, rv, wt);
  },
  set_voice_mode: async ({ mode }) => {
    const value = str(mode, "mode");
    updateConfig((c) => {
      c.voice_mode = value;
    });
    await audio.setVoiceMode(value);
  },
  set_vad_threshold: ({ thresholdDb }) => {
    const value = num(thresholdDb, "thresholdDb");
    updateConfig((c) => {
      c.vad_threshold_db = value;
    });
    audio.setVadThreshold(value);
  },
  get_audio_level: () => {
    voice();
    return audio.getAudioLevel();
  },
  get_input_devices: () => audio.getInputDevices(),
  get_output_devices: () => audio.getOutputDevices(),
  set_input_device: async ({ deviceName }) => {
    const name = str(deviceName, "deviceName");
    updateConfig((c) => {
      c.input_device = name;
    });
    await audio.setInputDevice(name);
  },
  set_output_device: async ({ deviceName }) => {
    const name = str(deviceName, "deviceName");
    updateConfig((c) => {
      c.output_device = name;
    });
    await audio.setOutputDevice(name);
  },
  start_mic_test: ({ monitor }) => audio.tests.startMicTest(monitor == null ? false : bool(monitor, "monitor")),
  stop_mic_test: () => audio.tests.stopMicTest(),
  start_output_test: () => audio.tests.startOutputTest(),
  stop_output_test: () => audio.tests.stopOutputTest(),
  // The browser gates the microphone, so unlike the desktop this really asks —
  // and unlike everywhere else in this file, it lets the refusal through.
  request_microphone: () => audio.requestMicrophone(),
  can_pick_output: () => audio.canPickOutput(),
  set_audio_setup_version: ({ version }) => {
    const v = u32(version, "version");
    updateConfig((c) => {
      c.audio_setup_version = v;
    });
  },
  // No session needed: the audio graph stands on its own, like the mic test
  start_spatial_test: ({ mode }) => {
    const m = proximityMode(mode);
    if (m === "off") fail("Pick 2d or 3d");
    return audio.spatial.startSpatialTest(m);
  },
  stop_spatial_test: () => audio.spatial.stopSpatialTest(),
  get_voice_stats: () => {
    voice();
    return audio.mixer.getVoiceStats();
  },
  get_call_stats: () => {
    voice();
    return audio.mixer.getCallStats();
  },
  // Web only (the self-test asks it): native voice is decoded in Rust
  get_voice_decoder: () => audio.mixer.voiceDecoder(),
  get_screen_audio_status: () => {
    voice();
    return audio.mixer.getScreenAudioStatus();
  },
};
