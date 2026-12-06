// The share sound's encoder settings. Pure functions only.

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  SHARE_SOUND_BITRATE,
  SOUND_COPIES_MS,
  shareSoundEncoderConfig,
  shareSoundGoesOut,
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
