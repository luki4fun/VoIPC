import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";

import { FAILURE_RULES, certificatesIn, failureOf, pinRejected } from "./failure-rules.ts";

const REPO = join(import.meta.dirname, "../../..");

/** Every Rust and TypeScript source that can say one of the sentences, tests left out. */
function sources(dir: string): string[] {
  return readdirSync(join(REPO, dir), { recursive: true, encoding: "utf8" })
    .filter((f) => /\.(rs|ts)$/.test(f) && !/test/.test(f) && !f.endsWith("failure-rules.ts"))
    .map((f) => readFileSync(join(REPO, dir, f), "utf8"));
}

test("every sentence looked for still stands in the source that says it", () => {
  // As one line: a long string is broken with `\` in Rust and `" + "` in TypeScript
  const all = [
    ...sources("client/src-tauri/src"),
    ...sources("client/src/web/backend"),
    ...sources("client/src/lib"),
    ...sources("crates/voipc-server/src"),
    ...sources("crates/voipc-relay-accounts/src"),
    ...sources("crates/voipc-crypto/src"),
  ]
    .join("\n")
    .replace(/\\\n\s*/g, "");
  // The TLS library's own words, in no source of ours
  const theirs = new Set([
    "invalid peer certificate",
    "certificate expired",
    "certificate not valid yet",
    "certificate not valid for name",
    // l4f-accounts
    "is not remembered any more",
  ]);
  for (const { has } of FAILURE_RULES) {
    if (!theirs.has(has)) assert.ok(all.includes(has), `nobody says "${has}" any more`);
  }
});

test("a connect that failed says what to do", () => {
  const cases: [string, string, RegExp][] = [
    [
      "Could not connect to nas:9987 (10.0.0.2:9987): invalid peer certificate: UnknownIssuer (QUIC over UDP). TCP fallback: TLS handshake with 10.0.0.2:9987 failed: invalid peer certificate: UnknownIssuer",
      "own_certificate",
      /own certificate/,
    ],
    [
      "Could not connect to nas:9987 (10.0.0.2:9987): invalid peer certificate: UnknownIssuer. This device knows the server by a public certificate",
      "was_public",
      /Somebody may be between you and it/,
    ],
    [
      "Could not connect to nas:9987 (10.0.0.2:9987): invalid peer certificate: certificate expired: verification time 5 (UNIX), but certificate is not valid after 4 (1 seconds ago) (QUIC over UDP)",
      "bad_certificate",
      /has run out/,
    ],
    [
      'Could not connect to 10.0.0.2:9987 (10.0.0.2:9987): invalid peer certificate: certificate not valid for name "10.0.0.2"; certificate is only valid for DnsName("voip.example.org")',
      "bad_certificate",
      /for another address/,
    ],
    ["Could not resolve voip.exmaple.org: failed to lookup address information", "no_address", /"voip\.exmaple\.org"/],
    ["No addresses found for nas", "no_address", /"nas"/],
    [
      "Timed out connecting to voip.example.org:9987 (QUIC over UDP). TCP fallback: Timed out connecting to voip.example.org:9987 over TCP",
      "no_answer",
      /^voip\.example\.org:9987 does not answer/,
    ],
    [
      "Could not reach https://nas:9987 (Failed to fetch) — is the server's certificate trusted by this browser?",
      "no_answer",
      /^nas:9987 does not answer.*accept it\.$/,
    ],
    ["Could not connect to nas:1 (10.0.0.2:1): refused", "no_answer", /^nas:1 does not answer/],
    [
      "Timed out connecting to nas:9987 (QUIC over UDP). TCP fallback: this server has no TCP fallback (if UDP to it is blocked, its operator can turn on tcp_fallback)",
      "udp_blocked",
      /blocks UDP/,
    ],
    [
      "Server certificate fingerprint changed for nas:9987. Remembered SHA-256 AA; offered SHA-256 BB",
      "pin_changed",
      /fingerprint changed/,
    ],
  ];
  for (const [raw, code, text] of cases) {
    const f = failureOf(raw);
    assert.equal(f.code, code, raw);
    assert.match(f.text, text);
    assert.equal(f.raw, raw);
  }
});

test("sign-in answers keep their own words and get a code", () => {
  for (const [raw, code] of [
    ["This device is not remembered on this server. Sign in with your password.", "not_remembered"],
    ["This browser is not remembered on this server. Sign in with your password.", "not_remembered"],
    ["This device is not remembered here any more. Sign in with your password.", "not_remembered"],
    ["This sign-in was not made on this connection. If you used a link, open the server's own address in VoIPC instead.", "other_connection"],
    ["That sign-in has ended. Start again in the app.", "sign_in_ended"],
    ["that name belongs to an account here — sign in, or pick another", "name_is_account"],
    ["This device's key is damaged. Sign in with your password.", "not_remembered"],
    ["Sign in with your password: anna", "use_password"],
    ["You are banned from this server: spam", "banned"],
  ]) {
    const f = failureOf(raw);
    assert.equal(f.code, code, raw);
    assert.equal(f.text, raw);
  }
  // Another key's damage is not this device's to sign in again for
  assert.equal(failureOf("The vault's identity key is damaged.").code, "other");
});

test("signed in on another device: one code for the refusal and for being shown out, and a browser tab counts", () => {
  for (const raw of ["You are signed in on another device.", "signed in on another device"]) {
    assert.equal(failureOf(raw).code, "signed_in_elsewhere");
    assert.match(failureOf(raw).text, /browser tab/);
  }
  assert.equal(failureOf("Wrong username or password.").code, "wrong_password");
});

test("a server that went from a public certificate to its own has the same way on as a changed one", () => {
  const untold = failureOf("Could not connect to nas:9987: invalid peer certificate: UnknownIssuer. This device knows the server by a public certificate");
  assert.ok(pinRejected(untold.code));
  assert.match(untold.text, /Forget pinned certificate/);
  assert.equal(certificatesIn(untold.raw), null);
  const raw =
    'Server certificate fingerprint changed for nas:9987. Only if you know the server\'s certificate was replaced, use "Forget pinned certificate" and connect again. ';
  const ticked = failureOf(`${raw}(remembered a public certificate; offered SHA-256 AB:CD)`);
  assert.ok(pinRejected(ticked.code));
  assert.deepEqual(certificatesIn(ticked.raw), { known: "a public certificate", offered: "AB:CD" });
  assert.deepEqual(certificatesIn(`${raw}(remembered SHA-256 12:34; offered SHA-256 AB:CD)`), { known: "12:34", offered: "AB:CD" });
  assert.ok(!pinRejected(failureOf("invalid peer certificate: UnknownIssuer").code));
});

test("what was tried stays in front of the reason", () => {
  assert.equal(failureOf("Could not join #lobby: Signal not initialized").text, "Could not join #lobby: you are not connected right now.");
  assert.equal(failureOf("Could not join #lobby: channel does not exist").text, "Could not join #lobby: that channel is gone.");
  // As a server before 1.18.0-rc.8 says it for a voice room
  assert.equal(failureOf("channel 12 does not exist").text, "That channel is gone.");
  assert.equal(failureOf("TCP send channel closed").text, "You are not connected right now.");
});

test("a server that stops says so in plain words", () => {
  assert.equal(failureOf("Server shutdown: server shutting down").text, "The server was stopped or is restarting.");
  assert.equal(failureOf("Server shutdown: updating to VoIPC 1.18.0").text, "The server is updating and will be back in a moment.");
});

test("a refused microphone and a closed share picker have their own codes", () => {
  assert.equal(failureOf("The system is blocking the microphone: Permission denied").code, "mic_refused");
  assert.match(failureOf("Microphone access denied").text, /address bar/);
  assert.equal(failureOf("Screen choice cancelled.").code, "cancelled");
  assert.equal(failureOf("The requested device is temporarily busy.").code, "other");
});

test("an unknown text stays as it is, without the Error a catch puts in front", () => {
  assert.deepEqual(failureOf(new Error("No such thing")), { code: "other", text: "No such thing", raw: "No such thing" });
  assert.equal(failureOf("Error: No such thing").text, "No such thing");
  assert.equal(failureOf("Could not save: Error: disk full").text, "Could not save: disk full");
  assert.equal(failureOf("NotAllowedError: Permission denied").text, "NotAllowedError: Permission denied");
});
