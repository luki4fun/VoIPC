import assert from "node:assert/strict";
import { test } from "node:test";

import { buildJoinLink, parseJoinFragment, parseJoinLink, readAddress } from "./invite.ts";

test("a link to sign up with: its code, whole, and the channel it opens", () => {
  const code = "A".repeat(43);
  assert.deepEqual(parseJoinFragment(`#join=${code}`), { code, channel: null });
  assert.deepEqual(parseJoinFragment(`join=${code}&channel=welcome`), { code, channel: "welcome" });
  for (const bad of ["#join=short", `#join=${code}x`, "#channel=x", "#join=", `#join=${"A".repeat(42)}!`]) {
    assert.equal(parseJoinFragment(bad), null, bad);
  }
  const link = buildJoinLink("ivy.l4f.cc", 9987, code, "the lobby");
  assert.equal(link, `https://ivy.l4f.cc:9987/#join=${code}&channel=the%20lobby`);
  assert.deepEqual(parseJoinLink(link), { host: "ivy.l4f.cc", port: 9987, code, channel: "the lobby" });
  assert.deepEqual(parseJoinLink(buildJoinLink("::1", 9987, code)), { host: "::1", port: 9987, code, channel: null });
  assert.equal(parseJoinLink(`http://ivy.l4f.cc/#join=${code}`), null, "https only");
  assert.equal(parseJoinLink("not a link"), null);
});

test("a server is understood however it was pasted", () => {
  for (const [text, host, port] of [
    ["https://voice.example.org:9987/", "voice.example.org", 9987],
    [" https://voice.example.org/ ", "voice.example.org", 443],
    ["https://[2001:db8::1]:9987/#x", "2001:db8::1", 9987],
    ["voice.example.org/", "voice.example.org", 1234],
    ["voice.example.org:9987", "voice.example.org", 9987],
    ["nas", "nas", 1234],
  ] as const) {
    assert.deepEqual(readAddress(text, 1234), { host, port }, text);
  }
  for (const bad of ["", "https://", "a:b:c"]) assert.equal(readAddress(bad), null, bad);
});
