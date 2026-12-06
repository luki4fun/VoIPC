// What a share's sound is sent as: its encoder's settings. Pure; the browser sharer
// (web/backend/screen-audio.ts) applies them, the desktop sharer's are l4f-audio's
// `Encoder::new_screen_audio` with the same numbers.

/** 20 ms frames at 48 kHz, as voice. */
export const SHARE_SOUND_RATE = 48_000;
export const SHARE_SOUND_FRAME_US = 20_000;

/** The share sound's bitrate in mono: the desktop sharer's SCREEN_AUDIO_BITRATE (screenshare/mod.rs). */
export const SHARE_SOUND_BITRATE = 64_000;

/** In stereo (row 5.3, owner's default): the desktop sharer's SCREEN_AUDIO_STEREO_BITRATE. */
export const SHARE_SOUND_STEREO_BITRATE = 128_000;

/** The protocol whose relays serve only viewers that decode a share's sound in stereo. */
export const SHARE_SOUND_STEREO_PROTOCOL = 28;

/**
 * Whether a share's sound goes out in stereo (row 5.3): only towards a relay on protocol 28 or
 * later. A relay admits only its own protocol, so everyone it serves is 1.16 or later and
 * decodes a share's sound in stereo; an older browser viewer decoded a stereo packet on a mono
 * decoder and concealed each lost frame 15-16 dB too quiet (skop F4). The desktop sharer, which
 * talks to older relays too, asks the same of its connection's protocol.
 */
export function shareSoundStereo(relayProtocol: number): boolean {
  return relayProtocol >= SHARE_SOUND_STEREO_PROTOCOL;
}

/**
 * The Opus encoder for a share's sound. Constant bitrate (row 5.2, op F2): every packet is
 * the bitrate x 20 ms long, sound or silence, as voice's are, so a packet's length says
 * nothing about the shared film, game or music. WebCodecs' default ("variable") gave a few
 * bytes for silence and a length that followed the content for each frame. Stereo (row 5.3):
 * two channels at `SHARE_SOUND_STEREO_BITRATE` (320-byte packets).
 */
export function shareSoundEncoderConfig(stereo = false): AudioEncoderConfig {
  return {
    codec: "opus",
    sampleRate: SHARE_SOUND_RATE,
    numberOfChannels: stereo ? 2 : 1,
    bitrate: stereo ? SHARE_SOUND_STEREO_BITRATE : SHARE_SOUND_BITRATE,
    bitrateMode: "constant",
    opus: { application: "audio", frameDuration: SHARE_SOUND_FRAME_US } as OpusEncoderConfig,
  };
}

/**
 * Whether the browser sharer sends its share's sound now (row 5.5, op F8): only while someone
 * watches, as the desktop sharer does. Before, it went out from the share's start, 64 kbps
 * and 50 datagrams a second beside our voice on the uplink, for the relay to drop. The
 * capture and its encoder keep running, so a first viewer hears the sound at once and the
 * packet sequence is never restarted.
 */
export function shareSoundGoesOut(viewers: number): boolean {
  return viewers > 0;
}

/**
 * How long after a viewer's loss report the share's sound goes out twice (row 5.4). Long:
 * a viewer reports only the 2 s windows in which it dropped video frames, and on a lossy link
 * its picture spends most of the time waiting for a keyframe, where it drops none; at 5 s the
 * copies were off for most of a lossy5 run (concealed 8.0-10.6 % against 11.0-13.7 %).
 */
export const SOUND_COPIES_MS = 30_000;

/**
 * Whether each share-sound packet goes out a second time, one frame later (row 5.4, op F5):
 * while a viewer reported loss in the last `SOUND_COPIES_MS` (`lossAt`, the page's clock;
 * -Infinity: never). Music runs in Opus's CELT mode, which has no in-band FEC, so a lost frame
 * was concealment; the copy is the same sealed bytes (a retransmission, not a second
 * encryption) and repairs all but the frames whose copy is lost too. The desktop sharer's
 * rule is `screenshare::sound_copies`.
 */
export function soundCopies(now: number, lossAt: number): boolean {
  return now - lossAt < SOUND_COPIES_MS;
}
