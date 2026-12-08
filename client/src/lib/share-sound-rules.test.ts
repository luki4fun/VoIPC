// The share sound's encoder settings. Pure functions only.

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  SHARE_SOUND_BITRATE,
  SHARE_SOUND_PENDING_MOST,
  SHARE_SOUND_STEREO_BITRATE,
  SOUND_COPIES_MS,
  shareSoundEncoderConfig,
  shareSoundFits,
  shareSoundGoesOut,
  shareSoundStereo,
  soundCopies,
} from "./share-sound-rules.ts";

test("row 5.2: a share's sound is encoded at a constant bitrate, as voice", () => {
  const config = shareSoundEncoderConfig();
  // Constant: every packet the same length, silence included (the size says nothing)
  assert.equal(config.bitrateMode, "constant");
  assert.equal(config.bitrate, SHARE_SOUND_BITRATE);
  assert.equal(config.codec, "opus");
  // Music and films, not speech: Opus's audio mode, in 20 ms frames as the lanes play them
  assert.deepEqual((config as { opus?: unknown }).opus, { application: "audio", frameDuration: 20_000 });
});

test("row 5.3: a share's sound is stereo at 128 kbps constant, only towards a protocol-28 relay", () => {
  // Older relays serve older viewers, whose browser decoder conceals a stereo frame 15 dB too quiet
  assert.equal(shareSoundStereo(27), false);
  assert.equal(shareSoundStereo(25), false);
  assert.equal(shareSoundStereo(28), true);
  assert.equal(shareSoundStereo(29), true);
  const stereo = shareSoundEncoderConfig(true);
  assert.equal(stereo.numberOfChannels, 2);
  assert.equal(stereo.bitrate, SHARE_SOUND_STEREO_BITRATE);
  assert.equal(SHARE_SOUND_STEREO_BITRATE, 128_000);
  assert.equal(stereo.bitrateMode, "constant");
  assert.deepEqual((stereo as { opus?: unknown }).opus, { application: "audio", frameDuration: 20_000 });
  // Mono stays as it was
  const mono = shareSoundEncoderConfig();
  assert.equal(mono.numberOfChannels, 1);
  assert.equal(mono.bitrate, SHARE_SOUND_BITRATE);
});

test("row 5.5: a share's sound goes out only while someone watches", () => {
  assert.equal(shareSoundGoesOut(0), false, "nobody watches: nothing sent");
  assert.equal(shareSoundGoesOut(1), true);
  assert.equal(shareSoundGoesOut(12), true);
});

test("row 5.4: the share's sound goes out twice only for a while after a viewer's loss report", () => {
  assert.equal(soundCopies(1_000, -Infinity), false, "no report ever");
  assert.equal(soundCopies(10_000, 6_000), true);
  assert.equal(soundCopies(6_000 + SOUND_COPIES_MS - 1, 6_000), true);
  assert.equal(soundCopies(6_000 + SOUND_COPIES_MS, 6_000), false, "the hold over");
});

test("P4b item 3: a share's sound is not written behind datagrams the connection has not taken (40-80 ms of it at most)", () => {
  assert.equal(shareSoundFits(0), true);
  assert.equal(shareSoundFits(SHARE_SOUND_PENDING_MOST - 1), true);
  assert.equal(shareSoundFits(SHARE_SOUND_PENDING_MOST), false, "the bench's lossy uplink held 350, 4 s of it");
  assert.equal(shareSoundFits(350), false);
  // Stereo with its copies is about 100 datagrams a second, without them 50: four wait 40-80 ms
  assert.ok(SHARE_SOUND_PENDING_MOST * 10 <= 80 && SHARE_SOUND_PENDING_MOST * 20 >= 40);
});
