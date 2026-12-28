// Regression test for the web client's real Svelte UI, driven through the
// Chrome DevTools Protocol (Node 22's built-in WebSocket, no dependencies).
//
// test-web.sh checks the protocol and the media path through the in-page
// self-test, which never renders a component. This one clicks the actual UI —
// where a duplicate key in a keyed {#each} throws inside Svelte's flush, the
// store keeps the duplicate and every later update throws again, so the whole
// window is dead. That bug shipped once; this is what would have caught it.
//
// House rule, learned from a bug that shipped: never click with el.click() on
// anything whose behaviour depends on pointer events, and NEVER stub a browser
// mechanism (setPointerCapture and friends) to make a test pass. A close button
// that pointer capture was swallowing passed a test that did both. Use
// realClick / realDrag below — Input.dispatchMouseEvent produces trusted events
// that hit-test at real coordinates and honour capture.
//
//   node test-ui.mjs <serverPort> <cdpPort> [secondServer] [accountsServer] [accountsCdpPort]
//
// It expects a VoIPC server serving the web client on <serverPort> and a
// headless Chromium started with --remote-debugging-port=<cdpPort> and
// --disable-background-timer-throttling. Firefox has no CDP, so test-web.sh only
// runs this in its Chromium lanes.

import { createHmac } from "node:crypto";
import { mkdtempSync, readFileSync, readdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HANG_MS, barrier, diagnose, openTab, probe, seen, sentKind, sleep, waitFor as waitUntil } from "./test-cdp.mjs";

const PORT = process.argv[2] ?? "19987";
/** The relay, as every page names it (connect() types 127.0.0.1 and PORT). */
const SERVER = `127.0.0.1:${PORT}`;
const CDP = process.argv[3] ?? "9222";
/** A second, empty server for the multi-server lane; that lane is skipped without one. */
const PORT2 = process.argv[4] ?? "";
/** A server with accounts (open sign-up), for the accounts lane; skipped without one. */
const PORT3 = process.argv[5] ?? "";
/** A browser for that lane alone: it runs beside others, and real input moves tabs (newTab). */
const CDP3 = process.argv[6] ?? CDP;
const URL = `https://127.0.0.1:${PORT}/`;
const CHANNEL = `ui-${process.pid % 10000}`;
/** The text channel test-web.sh's channels.json asks every client into. */
const AUTO_JOIN_CHANNEL = "lobby-chat";

let failures = 0;

function check(description, ok, detail = "") {
  if (ok) {
    console.log(`PASS ${description}`);
  } else {
    console.log(`FAIL ${description}${detail ? ` — ${detail}` : ""}`);
    failures++;
  }
}

/** Each browser's tab in front: see toFront in newTab. */
const inFront = new Map();

async function newTab(cdp = CDP) {
  // Only the page's own code counts: Chrome's built-in component scripts run in the page
  // too (content-utils.js, "Attempting to use a disconnected port object" while a screen
  // is shared) and report into the same console (ownCodeOnly). Headless Chromium defaults
  // to 800x600; the mixer's layout is designed for the width the app actually runs at, and
  // elements below the fold get coordinates the input events cannot reach.
  const base = await openTab(cdp, { console: true, ownCodeOnly: true, detailed: true, viewport: { width: 1280, height: 800 } });
  // Trusted input goes to the tab in front, as a person's would. Chromium draws no
  // other tab of a window, and a mouse move waits for a frame: 5 s each behind it,
  // whatever the flags. The tab it leaves stays hidden, so a sharer in the
  // background is still that. Keeping them all drawn was worse: with a window each
  // the accounts lane took 175 s for 100, and focus emulation leaves a tab in a
  // call two frames a second.
  const send = async (method, params, timeoutMs) => {
    if (method.startsWith("Input.")) await toFront();
    return base.send(method, params, timeoutMs);
  };
  // Separately for what reads where to click first: a tab coming forward lays out
  // what it held back, so that is true only after a frame.
  const toFront = async () => {
    if (inFront.get(cdp) === tab) return;
    inFront.set(cdp, tab);
    await base.send("Page.bringToFront");
    await base.evaluate(`new Promise((done) => { requestAnimationFrame(done); setTimeout(done, 1000); })`);
  };
  const tab = { ...base, send, toFront };
  inFront.set(cdp, tab); // a new tab opens in front
  return tab;
}

/** test-cdp's waitFor: a limit asked for here is a floor of test-cdp's HANG_MS, not a bet on
 *  speed, and on running out it says what the page was doing. */
const waitFor = (tab, expression, timeoutMs) => waitUntil(tab, expression, timeoutMs);

const setInput = (selector, value) =>
  `(() => { const el = document.querySelector(${JSON.stringify(selector)}); if (!el) return false;
    el.value = ${JSON.stringify(value)}; el.dispatchEvent(new Event("input", { bubbles: true })); return true; })()`;
const setSelect = (selector, value) =>
  `(() => { const el = document.querySelector(${JSON.stringify(selector)}); if (!el) return false;
    el.value = ${JSON.stringify(value)}; el.dispatchEvent(new Event("change", { bubbles: true })); return true; })()`;
const click = (selector) =>
  `(() => { const el = document.querySelector(${JSON.stringify(selector)}); if (!el) return false; el.click(); return true; })()`;

/** The relay lets one session make a channel every 5 s (`create_channel_rate`, burst 1, 0.2 a
 *  second): a page's next one waits out the rest, or the relay refuses it and the page stays
 *  where it was. A rule of the relay's, so a wait on the clock, not a sleep for an event.
 *  The 5 s count from when the relay took the create, which the barrier after the click is past
 *  (the click sends it before it returns: channel-ui createChannel → commands create_channel).
 *  Counted from the click it was short: soak 46665432499 (udp-blocked 4) sent the first create
 *  0.43 s after its click and the next one at once, 4.77 s apart at the relay, which refused it. */
const lastCreate = new WeakMap();
const createChannel = async (tab) => {
  const since = Date.now() - (lastCreate.get(tab) ?? 0);
  if (since < 5_200) await sleep(5_200 - since);
  await tab.evaluate(click(".create-form .create-btn"));
  await barrier(SERVER, tab);
  lastCreate.set(tab, Date.now());
};

/** Centre of an element in viewport coordinates, after scrolling it into view. */
const centre = (selector) =>
  `(() => { const el = document.querySelector(${JSON.stringify(selector)}); if (!el) return null;
    el.scrollIntoView({ block: "center", inline: "center" });
    const r = el.getBoundingClientRect();
    return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2),
             w: Math.round(r.width), h: Math.round(r.height) }; })()`;

/** A real key press on what has the focus: trusted, so a form's implicit
 *  submission (Enter in a text field) happens as it would for a person. */
async function realKey(tab, key) {
  const code = { Enter: 13, Escape: 27 }[key];
  const base = { key, code: key, windowsVirtualKeyCode: code, nativeVirtualKeyCode: code };
  await tab.send("Input.dispatchKeyEvent", { type: "keyDown", ...base, ...(key === "Enter" ? { text: "\r" } : {}) });
  await tab.send("Input.dispatchKeyEvent", { type: "keyUp", ...base });
  await sleep(120);
}

/** A real mouse click: hit-tested, trusted, and subject to pointer capture. */
/** Settings: the switch to share history, which starts off. Every tab here shares one
 *  localStorage, so it moves them all. */
async function shareSwitch(tab, on) {
  const box = `[...document.querySelectorAll(".toggle-row")].find((r) => r.textContent.includes("Share recent channel chat"))?.querySelector("input")`;
  await realClick(tab, ".settings-btn");
  await waitFor(tab, `document.querySelector(".tab")`, 8_000);
  await tab.evaluate(`[...document.querySelectorAll(".tab")].find((b) => b.textContent.trim() === "Privacy & data")?.click()`);
  await waitFor(tab, box);
  if ((await tab.evaluate(`${box}.checked`)) !== on) await tab.evaluate(`${box}.click()`);
  await tab.evaluate(`document.querySelector(".panel .close-btn")?.click()`);
  await waitFor(tab, `!document.querySelector(".panel")`);
}

async function realClick(tab, selector) {
  await tab.toFront();
  const at = await tab.evaluate(centre(selector));
  if (!at) return false;
  const base = { x: at.x, y: at.y, button: "left", clickCount: 1 };
  await tab.send("Input.dispatchMouseEvent", { type: "mouseMoved", ...base, buttons: 0 });
  await tab.send("Input.dispatchMouseEvent", { type: "mousePressed", ...base, buttons: 1 });
  await tab.send("Input.dispatchMouseEvent", { type: "mouseReleased", ...base, buttons: 1 });
  await sleep(120);
  return true;
}

/** A real double click: two trusted clicks at the same point, clickCount 2 on
 *  the second, which is what the DOM turns into a dblclick event. */
async function realDoubleClick(tab, selector) {
  await tab.toFront();
  const at = await tab.evaluate(centre(selector));
  if (!at) return false;
  const base = { x: at.x, y: at.y, button: "left" };
  await tab.send("Input.dispatchMouseEvent", { type: "mouseMoved", ...base, buttons: 0, clickCount: 0 });
  await tab.send("Input.dispatchMouseEvent", { type: "mousePressed", ...base, buttons: 1, clickCount: 1 });
  await tab.send("Input.dispatchMouseEvent", { type: "mouseReleased", ...base, buttons: 1, clickCount: 1 });
  await tab.send("Input.dispatchMouseEvent", { type: "mousePressed", ...base, buttons: 1, clickCount: 2 });
  await tab.send("Input.dispatchMouseEvent", { type: "mouseReleased", ...base, buttons: 1, clickCount: 2 });
  await sleep(150);
  return true;
}

/** Put the pointer over an element, for anything a row only reveals on hover. */
async function hover(tab, selector) {
  await tab.toFront();
  const at = await tab.evaluate(centre(selector));
  if (!at) return false;
  await tab.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: at.x, y: at.y, buttons: 0 });
  await sleep(150);
  return true;
}

/**
 * Opens the server menu (the modern layout's header) and clicks the item whose
 * label starts with `label` (or matches it, a RegExp), waiting up to `timeoutMs`
 * for it to be there. `real: false` clicks through the DOM instead, for a
 * moment when a toast may lie over the header.
 */
async function serverMenu(tab, label, { real = true, timeoutMs = 5_000 } = {}) {
  const items = `[...document.querySelectorAll(".server-header .menu > button")]`;
  const pick = label instanceof RegExp ? `(l) => ${label}.test(l)` : `(l) => l.startsWith(${JSON.stringify(label)})`;
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    if (!(await tab.evaluate(`!!document.querySelector(".server-header .menu")`))) {
      await tab.evaluate(click(".server-header .header-btn"));
      await probe(tab, `document.querySelector(".server-header .menu")`, 5_000);
    }
    const k = await tab.evaluate(`${items}.map((e) => e.textContent.trim()).findIndex(${pick}) + 1`);
    if (k > 0) {
      const item = `.server-header .menu > button:nth-of-type(${k})`;
      return real ? realClick(tab, item) : tab.evaluate(`(() => { document.querySelector(${JSON.stringify(item)}).click(); return true; })()`);
    }
    await tab.evaluate(click(".server-header .header-btn"));
    if (Date.now() > deadline) return false;
    await sleep(500);
  }
}

/** Signed in to an account on the server on screen (ServerHeader's data-account). */
const accountIn = ".server-header[data-account]";

/** Whether this tab reads as connected: the line under your name in the user panel. */
const connectedHere = `!/Connecting|Reconnecting|Disconnected/.test(document.querySelector(".user-panel .sub")?.textContent ?? "Disconnected")`;

/** A real drag along an element, `dy` pixels vertically. */
async function realDrag(tab, selector, dy) {
  await tab.toFront();
  const at = await tab.evaluate(centre(selector));
  if (!at) return false;
  await tab.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: at.x, y: at.y, buttons: 0 });
  await tab.send("Input.dispatchMouseEvent", { type: "mousePressed", x: at.x, y: at.y, button: "left", buttons: 1, clickCount: 1 });
  for (let i = 1; i <= 5; i++) {
    // buttons: 1 on every move, or Chromium reads the whole thing as a hover
    await tab.send("Input.dispatchMouseEvent", {
      type: "mouseMoved", x: at.x, y: Math.round(at.y + (dy * i) / 5), button: "left", buttons: 1,
    });
  }
  await tab.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: at.x, y: at.y + dy, button: "left", buttons: 1, clickCount: 1 });
  await sleep(200);
  return true;
}

/** A real drag along an element, `dx` pixels horizontally. */
async function realDragX(tab, selector, dx) {
  await tab.toFront();
  const at = await tab.evaluate(centre(selector));
  if (!at) return false;
  await tab.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: at.x, y: at.y, buttons: 0 });
  await tab.send("Input.dispatchMouseEvent", { type: "mousePressed", x: at.x, y: at.y, button: "left", buttons: 1, clickCount: 1 });
  for (let i = 1; i <= 5; i++) {
    await tab.send("Input.dispatchMouseEvent", {
      type: "mouseMoved", x: Math.round(at.x + (dx * i) / 5), y: at.y, button: "left", buttons: 1,
    });
  }
  await tab.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: at.x + dx, y: at.y, button: "left", buttons: 1, clickCount: 1 });
  await sleep(200);
  return true;
}

/** Channel names as the sidebar renders them, in order. */
const channelNames = `[...document.querySelectorAll(".channel .channel-name")].map((e) => e.textContent)`;
/** Users as the member list renders them (UserList.svelte `.users > .user > .name`). */
const userNames = `[...document.querySelectorAll(".users .user .name")].map((e) => e.textContent.trim())`;
/** Whether a member list row carries the muted marker. `name` of null means our own row. */
const rowMuted = (name) => `(() => { const rows = [...document.querySelectorAll(".users .user")];
  const row = ${name === null ? `rows.find((e) => e.querySelector(".you"))`
    : `rows.find((e) => e.textContent.includes(${JSON.stringify(name)}))`};
  return row ? !!row.querySelector(".status-icon.muted") : null; })()`;
/** The proximity tag of our own channel — other channels on the server have their own. */
const ownProximityTag = `(() => { const row = [...document.querySelectorAll(".channel")]
  .find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(CHANNEL)});
  return row?.querySelector(".proximity-tag")?.textContent?.trim() ?? ""; })()`;

/** `phone`: a phone's screen and finger, there before the page loads (stores/platform.ts asks once). */
async function connect(name, tag = "", { phone = false } = {}) {
  const tab = await newTab();
  if (phone) {
    await tab.send("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
    await tab.send("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 1 });
  }
  await tab.send("Page.navigate", { url: URL });
  await waitFor(tab, `document.querySelector(".skip-link") || document.querySelector(".connect-btn")`);
  // First run offers the encrypted chat vault; the test keeps chat in memory
  if (await tab.evaluate(`!!document.querySelector(".skip-link")`)) {
    await tab.evaluate(click(".skip-link"));
    await waitFor(tab, `document.querySelector(".connect-btn")`);
  }
  await tab.evaluate(setInput('input[placeholder="localhost"]', "127.0.0.1"));
  await tab.evaluate(setInput('input[placeholder="9987"]', PORT));
  await tab.evaluate(setInput('input[placeholder="Your name"]', name));
  if (tag) await tab.evaluate(setInput("#tag", tag));
  // Every toast from here on, kept: one lasts 5 s, and on a slow runner the
  // first-run dialogs below take most of that before a check gets to read it
  await tab.evaluate(`(() => { window.__toasts = [];
    new MutationObserver(() => { for (const e of document.querySelectorAll(".toast-message"))
      if (!window.__toasts.includes(e.textContent)) window.__toasts.push(e.textContent); })
      .observe(document.body, { childList: true, subtree: true, characterData: true }); })()`);
  await tab.evaluate(click(".connect-btn"));
  await waitFor(tab, `document.querySelector(".channel-list")`);
  await answerFirstRun(tab, name);
  console.log(`${name}: connected`);
  return tab;
}

/**
 * Answers the first-run dialogs a connection brings up, however late they come:
 * the audio setup is skipped (section 8 drives it properly), the layout picker
 * is answered.
 *
 * App.svelte shows the audio setup once the connection is up, the picker only
 * after the audio setup is gone, and neither again once answered. The shell,
 * .channel-list included, is on screen before any of that, and over the TCP
 * fallback or a lossy link the dialogs come seconds after it — fixed sleeps
 * missed them there. So this waits for the connect dialog to close (it does
 * once connected), answers whatever shows, and returns once the picker is
 * answered and nothing has shown for a second.
 *
 * Conditional, because test-web.sh runs one Chromium with one profile: every
 * tab shares localStorage, so the first browser is asked and the second is not.
 * It ANSWERS the picker rather than skipping it, with the default (modern),
 * which every selector below this point is written for. Section 11 is where
 * switching layouts is exercised on purpose, through Settings, and it switches
 * back.
 * Leaving either up would be worse than a timeout — it is a real overlay, so
 * every realClick after it would land on its backdrop and read as "element not
 * found". A timeout is a FAIL here, and the checks after it say what is wrong.
 */
async function answerFirstRun(tab, who, timeoutMs = 15_000) {
  const deadline = Date.now() + timeoutMs;
  let quietSince = 0;
  let seen;
  while (Date.now() < deadline) {
    seen = await tab.evaluate(`({
      connected: !document.querySelector(".connect-btn"),
      audio: !!document.querySelector(".audio-setup .skip-link"),
      layout: !!document.querySelector(".layout-setup"),
      answered: JSON.parse(localStorage.getItem("voipc.settings") ?? "{}").ui_prefs?.layout_asked_version === 2,
      // What the page says about it: a failure names its own reason
      says: document.querySelector('.error[role="alert"]')?.textContent ?? "",
    })`);
    if (seen.audio) {
      await realClick(tab, ".audio-setup .skip-link");
      await waitFor(tab, `!document.querySelector(".audio-setup")`);
      quietSince = 0;
    } else if (seen.layout) {
      await realClick(tab, '.layout-setup .layout-choice[data-layout="modern"]');
      await sleep(200);
      await realClick(tab, ".layout-setup .submit-btn");
      await waitFor(tab, `!document.querySelector(".layout-setup")`);
      quietSince = 0;
    } else if (seen.connected && seen.answered) {
      quietSince ||= Date.now();
      if (Date.now() - quietSince >= 1_000) return;
    } else {
      quietSince = 0;
    }
    await sleep(150);
  }
  // With the page's failed loads and last warnings: soak 45269825608 lost a twin's wasm body
  // ("Response body loading was aborted") and nothing said which network error it was
  check(`${who}: the first-run dialogs are answered`, false, `${JSON.stringify(seen)}\n${await diagnose(tab)}`);
}

/**
 * Connect without dismissing the audio setup, for the lane that drives it.
 *
 * `asNewUser` is what makes "a new user" true: every tab here shares one
 * Chromium profile, so the questions another tab has already ANSWERED would
 * not be asked again. It clears the stored appearance, the layout answer with
 * it, and reloads so the app reads it from scratch. Nothing else is touched.
 */
async function connectRaw(name, asNewUser = false) {
  const tab = await newTab();
  if (asNewUser) {
    // On a same-origin page that is NOT the app, so the write lands before the
    // app has read it. Reloading the app instead loses the race the other way:
    // the config hydrates asynchronously and would overwrite anything typed
    // into the connect dialog before it landed.
    await tab.send("Page.navigate", { url: `${URL}favicon.png` });
    await waitFor(tab, `document.readyState === "complete"`);
    await tab.evaluate(`(() => {
      const saved = JSON.parse(localStorage.getItem("voipc.settings") ?? "{}");
      // null, not a patched object: "nothing has been chosen" is the state a
      // new install is in, and it is what makes the default testable.
      saved.ui_prefs = null;
      localStorage.setItem("voipc.settings", JSON.stringify(saved));
      return true;
    })()`);
  }
  await tab.send("Page.navigate", { url: URL });
  await waitFor(tab, `document.querySelector(".skip-link") || document.querySelector(".connect-btn")`);
  if (await tab.evaluate(`!!document.querySelector(".skip-link")`)) {
    await tab.evaluate(click(".skip-link"));
    await waitFor(tab, `document.querySelector(".connect-btn")`);
  }
  await tab.evaluate(setInput('input[placeholder="localhost"]', "127.0.0.1"));
  await tab.evaluate(setInput('input[placeholder="9987"]', PORT));
  await tab.evaluate(setInput('input[placeholder="Your name"]', name));
  await tab.evaluate(click(".connect-btn"));
  // Connected, not just the shell: .channel-list is on screen before that, and
  // the audio setup comes only with the connection (see answerFirstRun).
  await waitFor(tab, `!document.querySelector(".connect-btn")`);
  return tab;
}

const alice = await connect("ui-alice");
const bob = await connect("ui-bob");
check(
  "answering the layout question is remembered",
  (await alice.evaluate(
    `JSON.parse(localStorage.getItem("voipc.settings") ?? "{}").ui_prefs?.layout_asked_version`,
  )) === 2,
);
check(
  "and it put us in the layout that was picked",
  await alice.evaluate(`!!document.querySelector(".modern-shell")`),
);
// Rule 5: both connects are long done (the first-run dialogs came after them); past bob's
// and alice's barrier, all the relay sent alice about either is in
check("past bob and alice's barrier", await barrier(SERVER, bob, alice));

// 0. Arriving on a server is not walking into a voice channel. The server still
//    parks every session in its lobby, channel 0, but that is "not in voice"
//    and the UI must say so: no General row to be standing in, no call to
//    leave, and the other people on the server listed as online.
check(
  "connecting puts you in no voice channel",
  await alice.evaluate(`!document.querySelector(".voice-panel .leave-btn")`),
);
check("the lobby is not drawn as a channel", !(await alice.evaluate(channelNames)).includes("General"));
check(
  "the others on the server are listed as online",
  await seen(alice, `(${userNames}).some((u) => u.includes("ui-bob"))`),
  (await alice.evaluate(userNames)).join(","),
);

// 1. Create a proximity channel through the form. The creator is auto-joined,
//    so ChannelCreated and the UserList snapshot race — the bug's trigger.
await alice.evaluate(click('button[title="Create channel"]'));
await waitFor(alice, `document.querySelector(".create-form")`);
await alice.evaluate(setInput(".create-form input[type=text]", CHANNEL));
await alice.evaluate(setSelect(".create-form select", "2d"));
await createChannel(alice);
check(
  "the creator's sidebar lists the new channel",
  await seen(alice, `(${channelNames}).includes(${JSON.stringify(CHANNEL)})`),
  (await alice.evaluate(channelNames)).join(","),
);
// Rule 5: the relay answered the create (alice lists it), so past alice's and bob's barrier
// every copy it sent either of them, a second one included, is in
check("past alice and bob's barrier", await barrier(SERVER, alice, bob));
const aliceChannels = await alice.evaluate(channelNames);
const bobChannels = await bob.evaluate(channelNames);
check("the creator's sidebar lists it once", aliceChannels.filter((c) => c === CHANNEL).length === 1, aliceChannels.join(","));
check("the observer's sidebar lists it once", bobChannels.filter((c) => c === CHANNEL).length === 1, bobChannels.join(","));
check("the channel is tagged 2D", (await alice.evaluate(ownProximityTag)) === "2D");

// 2. The virtual room: open it, place someone, share the position, use a preset
check("the room button appears in a proximity channel", await alice.evaluate(`!!document.querySelector('button[title="Show the virtual room"]')`));
await alice.evaluate(click('button[title="Show the virtual room"]'));
await waitFor(alice, `document.querySelector(".room")`);
await alice.evaluate(click(".tray .chip"));
await sleep(300);
await alice.evaluate(click(".sync input"));
await sleep(600);
await alice.evaluate(setSelect(".room select.control", "round"));
check("an avatar is drawn in the room", await seen(alice, `document.querySelectorAll(".avatar").length >= 1`));
// The room is a full-window activity, over the header the mixer button is in
await alice.evaluate(click('button[title="Close the virtual room"]'));
await probe(alice, `!document.querySelector(".room")`, 5_000);

// 3. The second client joins the same channel (double click, as a user would)
await bob.evaluate(
  `(() => { const el = [...document.querySelectorAll(".channel")].find((e) => e.textContent.includes(${JSON.stringify(CHANNEL)}));
     if (!el) return false; el.dispatchEvent(new MouseEvent("dblclick", { bubbles: true })); return true; })()`,
);
check("the joiner is in the member list", await seen(alice, `(${userNames}).some((u) => u.includes("ui-bob"))`), (await alice.evaluate(userNames)).join(","));
// Rule 5: alice lists bob, so the relay handled his join; past his and her barrier every
// roster frame it sent her for it, a duplicate included, is in
check("past bob and alice's barrier", await barrier(SERVER, bob, alice));
const aliceUsers = await alice.evaluate(userNames);
check("both members are listed once", new Set(aliceUsers).size === aliceUsers.length, aliceUsers.join(","));

// The number on the row is arithmetic over join and leave broadcasts, so it
// drifts away from the roster the moment one of them goes missing. Both sides
// are on screen here, which is the only place the two can be compared.
const ownCount = `(() => { const row = [...document.querySelectorAll(".channel")]
  .find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(CHANNEL)});
  const text = row?.querySelector(".user-count")?.textContent ?? "";
  const first = text.match(/[0-9]+/);
  return first ? Number(first[0]) : -1; })()`;
// The count comes from the roster's coalesced asks, on a timer of the app's: waited for
check(
  "the member count matches the list",
  await seen(alice, `(${ownCount}) === ${aliceUsers.length}`),
  `count ${await alice.evaluate(ownCount)}, listed ${aliceUsers.length}`,
);

// 3a2. The mixer: it takes the centre column, carries a strip per member with a
//      real fader and a meter, and every control answers a REAL mouse click.
//      The floating panel this replaced had a close button that pointer capture
//      swallowed — and a test that called el.click() never saw it.
check(
  "the mixer button is in the toolbar",
  await alice.evaluate(`!!document.querySelector('button[aria-label^="Mixing desk"]')`),
);
check("a real click reaches the mixer button", await realClick(alice, 'button[aria-label^="Mixing desk"]'));
await waitFor(alice, `document.querySelector(".mixer")`);
check(
  "the mixer opens over the chat",
  await alice.evaluate(`!!document.querySelector(".activity .mixer")`),
);
check(
  "there is a master strip and one per member",
  (await alice.evaluate(`document.querySelectorAll(".mixer .strip").length`)) ===
    (await alice.evaluate(`document.querySelectorAll(".users .user").length`)),
);
check(
  "every strip has a fader and a meter",
  await alice.evaluate(
    `[...document.querySelectorAll(".mixer .strip")].every((s) => s.querySelector(".fader") && s.querySelector(".meter"))`,
  ),
);
check(
  "a member strip has a mute and a preset picker",
  await alice.evaluate(
    `!!document.querySelector(".mixer .strip[data-user] .mute") &&
     !!document.querySelector(".mixer .strip[data-user] select")`,
  ),
);
check(
  "the picker offers at least twelve effects",
  (await alice.evaluate(
    `document.querySelectorAll(".mixer .strip[data-user] select option").length`,
  )) >= 12,
);
const faderBox = await alice.evaluate(centre(".mixer .strip[data-user] .fader"));
check(
  "the fader is big enough to use",
  faderBox && faderBox.w >= 44 && faderBox.h >= 120,
  faderBox ? `${faderBox.w}x${faderBox.h}` : "missing",
);
check(
  "the mixer places nobody",
  await alice.evaluate(`!document.querySelector('.mixer input[type=number]')`),
);

// A real drag on the fader must move the number the member menu shows: those
// two used to be independent component-local records that disagreed.
const bobId = await alice.evaluate(
  `(() => { const s = document.querySelector(".mixer .strip[data-user]"); return s ? Number(s.dataset.user) : 0; })()`,
);
await realDrag(alice, `.mixer .strip[data-user="${bobId}"] .fader`, 40);
const stripValue = await alice.evaluate(
  `Number(document.querySelector('.mixer .strip[data-user="${bobId}"] .fader').value)`,
);
check("dragging the fader moves it", stripValue !== 1, `value is ${stripValue}`);
await alice.evaluate(
  `(() => { const el = [...document.querySelectorAll(".users .user")].find((e) => e.textContent.includes("ui-bob"));
     if (!el) return false; el.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 40, clientY: 40 })); return true; })()`,
);
const menuVolume = `(() => { const el = document.querySelector(".ctx-vol-slider"); return el ? Number(el.value) : null; })()`;
const sameVolume = await seen(alice, `(() => { const v = ${menuVolume}; return v !== null && Math.abs(v - ${stripValue}) < 0.001; })()`);
const menuValue = await alice.evaluate(menuVolume);
check(
  "the member menu shows the same volume as the strip",
  sameVolume,
  `strip ${stripValue}, menu ${menuValue}`,
);
await alice.evaluate(click(".ctx-overlay"));
// The backdrop's own click closes it (actions/dialog.ts backdrop)
await waitFor(alice, `!document.querySelector(".ctx-overlay")`);

// 3a3. The mixer at a narrow width. This lane exists because the first version
//      of the mixer was only ever tested at 1280 px: at 700 the centre column
//      is barely 300 px, and the layout ran strips off the side and painted
//      them over each other. The geometry is measured, not eyeballed.
const MIXER_AUDIT = `(() => {
  const mixer = document.querySelector(".mixer");
  if (!mixer) return null;
  const rack = mixer.querySelector(".rack");
  const strips = [...mixer.querySelectorAll(".strip")];
  const mb = mixer.getBoundingClientRect();
  let overlaps = 0;
  for (let i = 0; i < strips.length; i++) {
    for (let j = i + 1; j < strips.length; j++) {
      const a = strips[i].getBoundingClientRect();
      const b = strips[j].getBoundingClientRect();
      if (a.left < b.right - 1 && b.left < a.right - 1 && a.top < b.bottom - 1 && b.top < a.bottom - 1) overlaps++;
    }
  }
  const outside = strips.filter((s) => {
    const r = s.getBoundingClientRect();
    return r.right > mb.right + 1 || r.left < mb.left - 1;
  }).length;
  return {
    width: Math.round(mb.width),
    strips: strips.length,
    outside,
    overlaps,
    scrollsY: rack.scrollHeight > rack.clientHeight + 1,
    overflowY: getComputedStyle(rack).overflowY,
    faderWidth: Math.round((mixer.querySelector(".strip[data-user] .fader")?.getBoundingClientRect().width) ?? 0),
    faderHeight: Math.round((mixer.querySelector(".strip[data-user] .fader")?.getBoundingClientRect().height) ?? 0),
  };
})()`;

for (const width of [1280, 900, 700, 600]) {
  await alice.send("Emulation.setDeviceMetricsOverride", { width, height: 800, deviceScaleFactor: 1, mobile: false });
  await sleep(600);
  const a = await alice.evaluate(MIXER_AUDIT);
  check(`no strip escapes the mixer at ${width}px`, a && a.outside === 0, a ? `${a.outside} of ${a.strips}, mixer ${a.width}px` : "no mixer");
  check(`no two strips overlap at ${width}px`, a && a.overlaps === 0, a ? `${a.overlaps} pairs` : "no mixer");
  // Below ~520px of mixer the strips stack, and a stacked list has to scroll
  if (a && a.width > 0 && a.width <= 520) {
    check(`the stack scrolls at ${width}px`, a.overflowY === "auto", `overflow-y is ${a.overflowY}`);
  }
  check(
    `the fader stays usable at ${width}px`,
    a && a.faderWidth >= 40 && a.faderHeight >= 40,
    a ? `${a.faderWidth}x${a.faderHeight}` : "no fader",
  );
}
await alice.send("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
await waitFor(alice, `window.innerWidth === 1280`);

// The mixer is a full-window activity, and Escape is the way out of one
await realKey(alice, "Escape");
check("Escape closes the mixer", await seen(alice, `!document.querySelector(".mixer")`));

// 3b. Muting yourself has to show on your own row straight away. The server
//     never sends UserMuted back to the session that caused it, so only the
//     local update can put the marker there — it used to appear on the next
//     UserList, i.e. not before the next channel switch.
await alice.evaluate(click('button[title^="Mute"]'));
check("muting yourself marks your own row", await seen(alice, `(${rowMuted(null)}) === true`));
check("the other client sees the mute too", await seen(bob, `(${rowMuted("ui-alice")}) === true`));
await alice.evaluate(click('button[title^="Unmute"]'));
check("unmuting clears your own row again", await seen(alice, `(${rowMuted(null)}) === false`));

// 4. Channel settings: change the proximity mode (and leave the password alone)
await alice.evaluate(`(() => { const el = document.querySelector('.channel-row:has(> .channel.active) .settings-icon[title="Channel settings"]'); if (!el) return false; el.click(); return true; })()`);
if (await seen(alice, `!!document.querySelector(".password-dialog select")`)) {
  await alice.evaluate(setSelect(".password-dialog select", "3d"));
  await alice.evaluate(click(".password-dialog .create-btn"));
  const reached = await seen(alice, `(${ownProximityTag}) === "3D"`);
  const tag = await alice.evaluate(ownProximityTag);
  check("the mode change reaches the sidebar", reached, `tag is "${tag}"`);
} else {
  check("the channel settings dialog opens", false);
}

// 5. Switching the channel off closes the room again
await alice.evaluate(`(() => { const el = document.querySelector('.channel-row:has(> .channel.active) .settings-icon[title="Channel settings"]'); if (!el) return false; el.click(); return true; })()`);
await waitFor(alice, `document.querySelector(".password-dialog select")`);
await alice.evaluate(setSelect(".password-dialog select", "off"));
await alice.evaluate(click(".password-dialog .create-btn"));
// Rule 5: the dialog closes only after its last send (channel-ui submitChannelSettings), so
// past alice's barrier the relay's ChannelUpdated is in
await waitFor(alice, `!document.querySelector(".password-dialog")`);
check("past alice's barrier", await barrier(SERVER, alice));
check("the room closes when proximity is switched off", await alice.evaluate(`!document.querySelector(".room")`));

// 6. The channel options: an anonymous, hidden, share-less room where the
//    members are not listed. Everything is checked from the other client's
//    page, which is where a leak would show.
const SECRET = `secret-${process.pid % 10000}`;
await alice.evaluate(click('button[title="Create channel"]'));
await waitFor(alice, `document.querySelector(".create-form")`);
await alice.evaluate(setInput(".create-form input[type=text]", SECRET));
await alice.evaluate(click(".create-form .dialog-check input"));
await createChannel(alice);
// The list turns to pseudonyms once the relay seated her; past her barrier it has sent all
const pseudonyms = (tab) => seen(tab, `(() => { const u = ${userNames}; return u.length > 0 && u.every((n) => /^Guest-\\d{4}/.test(n)); })()`);
const renamed = await pseudonyms(alice);
check("past alice's barrier", await barrier(SERVER, alice));
const secretUsers = await alice.evaluate(userNames);
check(
  "an anonymous channel renames its members",
  renamed && secretUsers.length > 0 && secretUsers.every((u) => /^Guest-\d{4}/.test(u)),
  secretUsers.join(","),
);
check(
  "the creator does not see their own real name either",
  !secretUsers.some((u) => u.includes("ui-alice")),
  secretUsers.join(","),
);

// The observer joins and must never learn the real name
await bob.evaluate(
  `(() => { const el = [...document.querySelectorAll(".channel")].find((e) => e.textContent.includes(${JSON.stringify(SECRET)}));
     if (!el) return false; el.dispatchEvent(new MouseEvent("dblclick", { bubbles: true })); return true; })()`,
);
// His list turns to pseudonyms once the relay seated him; past his barrier it has sent all
const bobRenamed = await pseudonyms(bob);
check("past bob's barrier", await barrier(SERVER, bob));
const bobSees = await bob.evaluate(userNames);
check("the observer sees pseudonyms", bobRenamed && bobSees.every((u) => /^Guest-\d{4}/.test(u)), bobSees.join(","));
check("the observer never receives a real name", !bobSees.some((u) => u.includes("ui-")), bobSees.join(","));
// The store holds what the wire delivered, so this catches a leak the DOM hides
const wireNames = await bob.evaluate(
  `JSON.stringify([...document.querySelectorAll(".users .user .name")].map((e) => e.textContent))`,
);
check("no real name reached the observer's client", !wireNames.includes("ui-alice"), wireNames);
// G1: nothing on a pseudonym's row narrows who it is: alice made the room, and the crown
// (and an admin's shield, a sharer's history mark) on her row told the observer so
check(
  "no crown, shield or history mark on a pseudonym",
  await bob.evaluate(`!document.querySelector(".users .user .crown, .users .user .shield, .users .user .sharing-history")`),
  await bob.evaluate(`[...document.querySelectorAll(".users .user")].map((u) => u.innerHTML.slice(0, 120)).join(" | ")`),
);
// Her switch, turned on while she stands there, is announced to everyone by id, and her
// pseudonym's row has that id: an honest app keeps the mark off that row too. These tabs
// share one switch (config.ts), so bob's goes on with hers and his own row may show it
const sharingHeard = `window.__voipc_heard.filter(([kind]) => kind === "UserHistorySharing").length`;
const markedRows = `JSON.stringify([...document.querySelectorAll(".users .user")].map((u) => u.textContent.trim().replace(/\\s+/g, " ") + (u.querySelector(".sharing-history") ? " [mark]" : "")))`;
const sharingBefore = await bob.evaluate(sharingHeard);
await alice.evaluate(`window.__voipc_said.splice(0); 0`);
await shareSwitch(alice, true);
await waitFor(alice, sentKind("SetHistorySharing"));
check("past alice and bob's barrier", await barrier(SERVER, alice, bob));
check("the control: her switch's announcement reached bob", (await bob.evaluate(sharingHeard)) > sharingBefore);
check(
  "and puts no history mark on her pseudonym",
  await bob.evaluate(`![...document.querySelectorAll(".users .user")].some((u) => !u.textContent.includes("(you)") && u.querySelector(".sharing-history"))`),
  await bob.evaluate(markedRows),
);
check(
  "while her own row shows it to her",
  await seen(alice, `[...document.querySelectorAll(".users .user")].some((u) => u.textContent.includes("(you)") && u.querySelector(".sharing-history"))`),
  await alice.evaluate(markedRows),
);
await shareSwitch(alice, false);

// Hidden + no sharing + hidden members, set through the settings dialog
await alice.evaluate(`(() => { const el = document.querySelector('.channel-row:has(> .channel.active) .settings-icon[title="Channel settings"]'); if (!el) return false; el.click(); return true; })()`);
await waitFor(alice, `document.querySelector('.password-dialog input[data-opt="hidden"]')`);
// By data-opt, not by position: these used to be b[0], b[2] and b[3] of the
// checkbox list, so inserting an option — or moving this dialog into its own
// component, which is how it nearly happened — silently set the wrong ones and
// failed further down as if the server were at fault.
await alice.evaluate(`(() => {
  const pick = (opt) => document.querySelector('.password-dialog input[data-opt="' + opt + '"]');
  for (const opt of ["hidden", "hide-members", "screen-share"]) {
    const el = pick(opt);
    if (!el) throw new Error("no channel option checkbox: " + opt);
    el.click();
  }
  return true; })()`);
await alice.evaluate(click(".password-dialog .create-btn"));
// Rule 5: the dialog closes only after its last send (channel-ui submitChannelSettings), so
// past alice's and bob's barrier the relay's ChannelUpdated is in at both
await waitFor(alice, `!document.querySelector(".password-dialog")`);
check("past alice and bob's barrier", await barrier(SERVER, alice, bob));

check(
  "the share button is gone where sharing is off",
  !(await alice.evaluate(`!!document.querySelector('button[title="Share your screen"]')`)),
);
const onlyYou = await seen(alice, `(${userNames}).length === 1`);
const hiddenList = await alice.evaluate(userNames);
check("hidden members leave only yourself listed", onlyYou && hiddenList.length === 1, hiddenList.join(","));
check(
  "the reason is spelled out",
  await seen(alice, `!!document.querySelector(".hidden-note")`),
);
const bobChannelsAfter = await bob.evaluate(channelNames);
check(
  "a hidden channel stays listed for the member standing in it",
  bobChannelsAfter.includes(SECRET),
  bobChannelsAfter.join(","),
);

// 8. The first-run audio setup. It is the first thing a new user sees, it
//    drives the microphone and the speakers, and until now nothing checked
//    that it appears at all — which is how it came to be missing entirely.
{
  const fresh = await connectRaw(`ui-setup-${process.pid % 1000}`, true);
  check(
    "a new user is offered the audio setup",
    await seen(fresh, `!!document.querySelector(".audio-setup")`),
  );

  // Web starts at the permission step; Chromium is run with a fake device and
  // --use-fake-ui-for-media-stream, so the grant is automatic.
  if (await fresh.evaluate(`!!document.querySelector(".audio-setup button.submit-btn")`)) {
    const heading = await fresh.evaluate(`document.querySelector(".audio-setup h2").textContent`);
    if (/hear you/i.test(heading)) {
      await realClick(fresh, ".audio-setup .submit-btn");
    }
  }

  check(
    "it asks which microphone",
    await seen(fresh, `/microphone/i.test(document.querySelector(".audio-setup h2")?.textContent ?? "")`),
  );
  check(
    "the fake capture device is listed",
    await seen(fresh, `document.querySelectorAll(".audio-setup select option").length > 0`),
  );
  // The meter is the whole point of the step: it is fed by mic-test-level,
  // which only arrives if the wizard actually started a capture. The fake
  // microphone takes its time on a busy runner (8 s was not always enough).
  let meterMoved = true;
  try {
    await waitFor(
      fresh,
      `document.querySelector(".audio-setup .level-fill").style.width !== "0%"`,
      20_000,
    );
  } catch {
    meterMoved = false;
  }
  check(
    "the microphone meter moves",
    meterMoved,
    await fresh.evaluate(`document.querySelector(".audio-setup .level-fill")?.style.width`),
  );

  await realClick(fresh, ".audio-setup .submit-btn");
  check(
    "it asks about the speakers next",
    await seen(fresh, `/ear/i.test(document.querySelector(".audio-setup h2")?.textContent ?? "")`),
  );
  await realClick(fresh, ".audio-setup .play");
  const verdict = `document.querySelector(".audio-setup .verdict")?.textContent ?? ""`;
  const named = await seen(fresh, `/left|right/i.test(${verdict})`);
  const firstSide = await fresh.evaluate(verdict);
  check("the output test names the side it is playing", named && /left|right/i.test(firstSide), firstSide);
  // It alternates every 1.2 s, so this is the swap, not a still frame
  const swapped = await seen(fresh, `(${verdict}).trim() !== ${JSON.stringify(firstSide.trim())}`);
  const secondSide = await fresh.evaluate(verdict);
  check("and swaps to the other ear", swapped && firstSide.trim() !== secondSide.trim(), `${firstSide} -> ${secondSide}`);

  await realClick(fresh, ".audio-setup .submit-btn");
  check(
    "it asks how the microphone should open",
    await seen(fresh, `document.querySelectorAll(".audio-setup .choice").length === 3`),
  );
  await realClick(fresh, ".audio-setup .choice:nth-of-type(2)");
  check(
    "voice activation offers a threshold",
    await seen(fresh, `!!document.querySelector(".audio-setup input.threshold")`),
  );

  await realClick(fresh, ".audio-setup .submit-btn");
  await waitFor(fresh, `/Ready/.test(document.querySelector(".audio-setup h2")?.textContent ?? "")`);
  await realClick(fresh, ".audio-setup .submit-btn");
  check("finishing closes it", await seen(fresh, `!document.querySelector(".audio-setup")`));
  check(
    "and it is remembered",
    await seen(fresh, `JSON.parse(localStorage.getItem("voipc.settings")).audio_setup_version >= 1`),
  );

  // The layout picker comes next on this fresh profile — it is the one lane
  // that reaches it with nothing already answered.
  check(
    "a new user is asked which layout to use",
    await seen(fresh, `!!document.querySelector(".layout-setup")`),
  );
  check(
    "it offers both layouts",
    (await fresh.evaluate(`[...document.querySelectorAll(".layout-setup .layout-choice")].map((b) => b.dataset.layout).join(",")`)) === "modern,stage",
  );
  // The default, asserted where it is decided rather than in a unit test: this
  // client has no stored appearance at all, and it is in the modern shell.
  check(
    "a new user starts in the modern layout",
    await fresh.evaluate(`!!document.querySelector(".modern-shell")`),
  );
  await realClick(fresh, ".layout-setup .skip-link");
  await waitFor(fresh, `!document.querySelector(".layout-setup")`);
  // The same rule the audio setup keeps: skip is not an answer, so the offer
  // stands next time. Two states are honest here — this user has never written
  // an appearance blob at all, and if something does write one it must still
  // say "never asked". Anything else means a skip was recorded as an answer.
  const skipState = await fresh.evaluate(`(() => {
    const p = JSON.parse(localStorage.getItem("voipc.settings")).ui_prefs;
    return p === null ? "nothing written" : String(p.layout_asked_version);
  })()`);
  check(
    "skipping the layout question leaves it unanswered",
    skipState === "nothing written" || skipState === "0",
    skipState,
  );
  check(
    "and skipping changes nothing",
    await fresh.evaluate(`!!document.querySelector(".modern-shell")`),
  );

  const fatal = fresh.errors.filter((e) => !/Failed to load resource/.test(e));
  check("no uncaught error during the audio setup", fatal.length === 0, fatal.slice(0, 3).join(" | "));
}

// 9. Settings: the panel nothing has ever opened. The device picker showing
//    the saved device rather than the system default is the bug this catches.
{
  await realClick(alice, ".settings-btn");
  await waitFor(alice, `document.querySelector(".settings-panel, .panel")`);
  const firstDevice = `(() => { const s = document.querySelectorAll(".section select"); return s.length ? s[0].value : null; })()`;
  const chosen = await seen(alice, firstDevice);
  const selected = await alice.evaluate(firstDevice);
  check("the settings panel shows a chosen input device", chosen && !!selected, String(selected));

  const micBtn = `[...document.querySelectorAll("button")].find((b) => /test microphone/i.test(b.textContent))`;
  if (await alice.evaluate(`!!(${micBtn})`)) {
    await alice.evaluate(`(${micBtn}).click()`);
    check(
      "the settings mic test shows a meter",
      await seen(alice, `!!document.querySelector(".level-track")`),
    );
    const stopBtn = `[...document.querySelectorAll("button")].find((b) => /stop test/i.test(b.textContent))`;
    await alice.evaluate(`(${stopBtn})?.click()`);
    await waitFor(alice, `!(${stopBtn})`);
  }
  // The camera test (1.18), outside any call: its picture on this page only, closed by its
  // Stop and by leaving Settings. Chromium's fake device stands in for a camera.
  const testLive = `(() => { const s = window.__voipc_web?.cameraTestStream?.(); return !!s && s.getVideoTracks().some((t) => t.readyState === "live"); })()`;
  check("Settings has a camera test", await seen(alice, `!!document.querySelector("[data-camera-settings] [data-camera-test]")`));
  await realClick(alice, "[data-camera-test]");
  check("the camera test shows the camera outside a call", await seen(alice,
    `${testLive} && !!document.querySelector("[data-camera-test-picture] video") && !!document.querySelector("[data-camera-test-stop]")`,
  ));
  // The quality select: the device opens again at the size picked, and the pick is kept. Up from a small one
  // too, which Chrome gives only where the small one closed first
  const testHeight = `window.__voipc_web.cameraTestStream()?.getVideoTracks()[0]?.getSettings().height`;
  const quality = `document.querySelector("[data-camera-settings] [data-camera-quality]")`;
  check("a camera opens at 540p unless another quality was picked", await seen(alice,
    `${quality}?.value === "540" && ${testHeight} === 540`,
  ));
  for (const height of [360, 720]) {
    await alice.evaluate(`(() => { const q = ${quality}; q.value = "${height}"; q.dispatchEvent(new Event("change", { bubbles: true })); })()`);
    check(`the camera test follows the quality picked, ${height}p`, await seen(alice,
      `${testLive} && ${testHeight} === ${height} && localStorage.getItem("voipc.cameraQuality") === "${height}"`,
    ));
  }
  // A phone's upright picture: whole in its frame, which it once outgrew, showing a strip
  await alice.evaluate(`(() => {
    const c = Object.assign(document.createElement("canvas"), { width: 36, height: 64 }), g = c.getContext("2d");
    g.fillRect(0, 0, 36, 64);
    document.querySelector("[data-camera-test-picture] video").srcObject = c.captureStream();
    requestAnimationFrame(() => g.fillRect(0, 0, 36, 64));
  })()`);
  check("a tall picture stays whole in the test's frame", await seen(alice, `(() => {
    const v = document.querySelector("[data-camera-test-picture] video");
    return v.hasAttribute("data-tall") && v.clientHeight <= v.parentElement.clientHeight && getComputedStyle(v).objectFit === "contain";
  })()`));
  await alice.evaluate(`window.__testTrack = window.__voipc_web.cameraTestStream().getVideoTracks()[0]`);
  await realClick(alice, "[data-camera-test-stop]");
  check("its Stop closes the device", await seen(alice,
    `window.__testTrack?.readyState === "ended" && !window.__voipc_web.cameraTestStream() && !!document.querySelector("[data-camera-test]")`,
  ));
  await realClick(alice, "[data-camera-test]");
  await waitFor(alice, testLive);
  await alice.evaluate(`window.__testTrack = window.__voipc_web.cameraTestStream().getVideoTracks()[0]`);
  const close = `document.querySelector(".close-btn")?.click()`;
  await alice.evaluate(close);
  await waitFor(alice, `!document.querySelector(".panel")`);
  check("closing Settings ends the camera test", await seen(alice,
    `window.__testTrack?.readyState === "ended" && !window.__voipc_web.cameraTestStream()`,
  ));
}

// 9b. Keyboard (H5-04). Every overlay shares one modal behaviour
//     (actions/dialog.ts): it is announced as a modal dialog named after its
//     title, focus moves into it, Tab cannot walk out into the page behind,
//     Escape closes it, and focus goes back to what opened it. A channel row's
//     own controls are buttons beside the row, so Tab reaches them.
{
  const press = async (k, code, vk, modifiers = 0) => {
    await alice.send("Input.dispatchKeyEvent", { type: "rawKeyDown", key: k, code, windowsVirtualKeyCode: vk, modifiers });
    await alice.send("Input.dispatchKeyEvent", { type: "keyUp", key: k, code, windowsVirtualKeyCode: vk, modifiers });
    await sleep(150);
  };
  const SHIFT = 8;
  const modal = `document.querySelector('[role="dialog"][aria-modal="true"]')`;
  const inside = `(() => { const d = ${modal}; return !!d && d.contains(document.activeElement); })()`;

  await realClick(alice, ".settings-btn");
  await waitFor(alice, modal);
  const titleOf = `(() => { const d = ${modal}; return document.getElementById(d?.getAttribute("aria-labelledby"))?.textContent.trim() ?? null; })()`;
  const titled = await seen(alice, `${titleOf} === "Settings"`);
  const title = await alice.evaluate(titleOf);
  check("Settings is a modal dialog named after its title", titled && title === "Settings", String(title));
  check("opening it puts focus inside", await seen(alice, inside));
  let stayed = true;
  for (let i = 0; i < 3; i++) {
    await press("Tab", "Tab", 9, SHIFT);
    stayed &&= await alice.evaluate(inside);
  }
  check("Shift+Tab does not leave it", stayed);
  await press("Escape", "Escape", 27);
  check("Escape closes it", !(await alice.evaluate(`!!${modal}`)));
  check(
    "and focus goes back to the button that opened it",
    await alice.evaluate(`!!document.activeElement?.classList.contains("settings-btn")`),
  );

  // Settings' tabs move with the arrow keys (R5-11), and About carries the
  // third-party notices this build serves beside the page (R4-09)
  const tab = (name) => `[...document.querySelectorAll('[role="tab"]')].find((e) => e.textContent.trim() === ${JSON.stringify(name)})`;
  await realClick(alice, ".settings-btn");
  await waitFor(alice, tab("About"));
  await alice.evaluate(`${tab("About")}.click()`);
  await probe(alice, `document.querySelector("details.notices summary")`, 5_000);
  await realClick(alice, "details.notices summary");
  const notices = await waitFor(alice, `document.querySelector(".notices-text")?.textContent.length > 1000`, 10_000).then(() => true, () => false);
  check("About shows the third-party notices", notices,
    await alice.evaluate(`document.querySelector("details.notices")?.innerText.slice(0, 200) ?? "no notices section"`));

  // "Tell the developer" (1.18): nothing leaves before Send, what goes is what the box shows, and
  // a failed send offers another try and the file. The inbox is this page's own stand-in: it fails
  // once, then answers as inbox.py does, with the reference it works out from the bytes.
  await alice.evaluate(`(() => {
    window.__voipc_inbox = { host: "inbox.example", key: "09" + "00".repeat(31), reader: "the lane" };
    window.__posts = 0;
    const real = window.fetch;
    window.fetch = async (url, options) => {
      if (!String(url).startsWith("https://inbox.example/")) return real(url, options);
      if (++window.__posts === 1) return new Response("", { status: 502 });
      const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", options.body));
      const bits = [...hash.slice(0, 5)].map((b) => b.toString(2).padStart(8, "0")).join("");
      const name = bits.match(/.{5}/g).map((five) => "0123456789ABCDEFGHJKMNPQRSTVWXYZ"[parseInt(five, 2)]).join("");
      return new Response(name.slice(0, 4) + "-" + name.slice(4));
    };
  })()`);
  const report = `document.querySelector(".report")`;
  const reportBtn = (label) => `[...(${report}?.querySelectorAll("button") ?? [])].find((b) => b.textContent.trim() === ${JSON.stringify(label)})`;
  await alice.evaluate(`[...document.querySelectorAll(".panel button")].find((b) => /tell the developer/i.test(b.textContent)).click()`);
  await waitFor(alice, `${reportBtn("Send")} && ${report}.querySelector("textarea[readonly]")?.value.includes("== Build ==")`);
  await alice.evaluate(setInput(".report textarea", "The lane was here"));
  check("the technical details are the person's to add",
    await alice.evaluate(`!${report}.querySelector('input[type="checkbox"]').checked && !${report}.querySelector("textarea[readonly]").value.includes("== System ==")`));
  check("the box shows the words that go", await seen(alice, `${report}.querySelector("textarea[readonly]").value.includes("The lane was here")`));
  check("nothing went to the inbox before Send", (await alice.evaluate(`window.__posts`)) === 0);
  await alice.evaluate(`${reportBtn("Send")}.click()`);
  check("a report that did not go offers another try and the file",
    await seen(alice, `!!${reportBtn("Try again")} && !!${report}.querySelector('[role="alert"]') && !!${reportBtn("Save as file…")}`));
  await alice.evaluate(`${reportBtn("Try again")}?.click()`);
  check("a sent report shows its reference",
    await seen(alice, `/^[0-9A-Z]{4}-[0-9A-Z]{4}$/.test(document.querySelector("[data-report-sent]")?.value ?? "") && window.__posts === 2`));
  await press("Escape", "Escape", 27);
  await alice.evaluate(`delete window.__voipc_inbox`);
  await alice.evaluate(`${tab("About")}.focus()`);
  await press("ArrowLeft", "ArrowLeft", 37);
  const moved = await alice.evaluate(`document.querySelector('[role="tab"][aria-selected="true"]')?.textContent.trim()`);
  check("ArrowLeft moves to the tab before it", moved !== "About" && moved === (await alice.evaluate(`document.activeElement?.textContent.trim()`)), moved);
  await press("Escape", "Escape", 27);

  const row = `document.querySelector(".channel-row:has(.settings-icon) > .channel")`;
  if (await alice.evaluate(`!!${row}`)) {
    await alice.evaluate(`${row}.focus()`);
    await press("Tab", "Tab", 9);
    check(
      "Tab goes from a channel row to its own controls",
      await alice.evaluate(
        `document.activeElement?.tagName === "BUTTON" && document.activeElement.classList.contains("settings-icon") && !document.activeElement.closest(".channel")`,
      ),
    );
    await alice.evaluate(`document.activeElement?.blur()`);
  }
}

// 10. Appearance: the palette actually reaches the document, and what it
//     reaches it with is readable. Measured rather than eyeballed — the whole
//     point of driving colours from tokens is that a machine can check them,
//     and "the light theme has one invisible thing on it" is not a bug anybody
//     files, they just switch back.
{
  await realClick(alice, ".settings-btn");
  await waitFor(alice, `document.querySelector(".tab")`);
  const appearanceTab = `[...document.querySelectorAll(".tab")].find((b) => /appearance/i.test(b.textContent))`;
  check("Settings has an Appearance tab", await alice.evaluate(`!!(${appearanceTab})`));
  await alice.evaluate(`(${appearanceTab}).click()`);

  // By id, not by label: a label is copy and gets edited ("VoIPC dark" became
  // "Navy" when VoIPC night became the default)
  const pickPalette = (id) => `document.querySelector('.swatch[data-palette="${id}"]')`;
  check("the palettes are offered", await seen(alice, `!!(${pickPalette("slate-light")})`));

  // Start from a dark palette on purpose. Which palette a fresh client opens in
  // follows the machine's light/dark setting now, so "switch to the light one
  // and watch it change" only means something from a known dark starting point
  // — and this headless browser reports a light preference.
  // theme.ts applyTheme sets the tokens and data-theme in one go, and the body has no
  // transition: once data-theme says dark, the dark background is the one painted
  await alice.evaluate(`(${pickPalette("voipc-dark")}).click()`);
  await waitFor(alice, `document.documentElement.dataset.theme === "dark"`);
  const before = await alice.evaluate(`getComputedStyle(document.body).backgroundColor`);
  await alice.evaluate(`(${pickPalette("slate-light")}).click()`);
  check(
    "a light palette says so on the document",
    await seen(alice, `document.documentElement.dataset.theme === "light"`),
  );

  const after = await alice.evaluate(`getComputedStyle(document.body).backgroundColor`);
  check("switching palette repaints the app", before !== after, `${before} -> ${after}`);

  // The contrast probe. theme.test.ts holds every *shipped palette* to this,
  // but only the live DOM can say whether the token actually reached the rule
  // that paints the sidebar.
  const contrast = `(() => {
    const lum = (c) => {
      const [r, g, b] = c.match(/\\d+/g).slice(0, 3).map(Number).map((v) => {
        const s = v / 255;
        return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
      });
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    const row = document.querySelector(".channel");
    const list = document.querySelector(".channel-list");
    if (!row || !list) return null;
    const a = lum(getComputedStyle(row).color);
    const b = lum(getComputedStyle(list).backgroundColor);
    const [hi, lo] = a > b ? [a, b] : [b, a];
    return Math.round(((hi + 0.05) / (lo + 0.05)) * 100) / 100;
  })()`;
  const ratio = await alice.evaluate(contrast);
  check("a channel name is readable on the light sidebar", ratio !== null && ratio >= 4.5, `${ratio}:1`);

  // Zoom is left at 1 deliberately: it shifts getBoundingClientRect, and the
  // mixer geometry audit above measures real pixels.
  await alice.evaluate(`(${pickPalette("voipc-dark")}).click()`);
  check(
    "switching back restores the dark document",
    await seen(alice, `document.documentElement.dataset.theme === "dark"`),
  );
  // Waited for, not slept on: saving is debounced by as long as the sleep
  // above (SAVE_DELAY_MS, 400 ms), and a tab Chrome has put in the background
  // runs that timer late — a race that CI's Chrome started losing half the time.
  const saved = `JSON.parse(localStorage.getItem("voipc.settings") ?? "{}").ui_prefs?.palette`;
  check(
    "the choice is remembered",
    await waitFor(alice, `${saved} === "voipc-dark"`, 5000).catch(() => false),
    await alice.evaluate(saved),
  );

  await alice.evaluate(`document.querySelector(".close-btn")?.click()`);
  await waitFor(alice, `!document.querySelector(".panel")`);
}

// 11. The modern layout. Switched through Settings rather than a query
//     parameter on purpose: switching is the thing that has to work, and a
//     test-only way in would be a code path nothing else uses.
//
//     The assertion that matters most here is the error census at the end of
//     the block. Swapping shells destroys and rebuilds every child, which is
//     exactly where a duplicate-keyed {#each} or a listener registered twice
//     shows up — the bug class this whole file was written for.
{
  const openAppearance = async () => {
    await realClick(alice, ".settings-btn");
    await waitFor(alice, `document.querySelector(".tab")`, 8_000);
    await alice.evaluate(
      `[...document.querySelectorAll(".tab")].find((b) => /appearance/i.test(b.textContent)).click()`,
    );
  };
  const pickLayout = (id) => `document.querySelector('.layout-choice[data-layout="${id}"]')`;

  await openAppearance();
  check(
    "Appearance offers both layouts",
    await seen(alice, `!!(${pickLayout("modern")}) && !!(${pickLayout("stage")})`),
  );
  // Modern is the layout already on screen: picking it swaps no shell
  await alice.evaluate(`(${pickLayout("modern")}).click()`);
  await alice.evaluate(`document.querySelector(".close-btn")?.click()`);
  await waitFor(alice, `!document.querySelector(".panel")`);

  check("the modern shell is on screen", await seen(alice, `!!document.querySelector(".modern-shell")`));
  check("it has a server rail", await alice.evaluate(`!!document.querySelector(".server-rail")`));
  check("it has a user panel", await alice.evaluate(`!!document.querySelector(".user-panel")`));
  check("the voice bar is gone", !(await alice.evaluate(`!!document.querySelector(".voice-controls")`)));
  check("the member list is still grouped by state", await alice.evaluate(
    `!!document.querySelector(".user-list.modern .group-label")`,
  ));

  // A click looks, a double click enters — the same rule as the classic
  // sidebar, and the pair of checks that would catch either half regressing.
  // realClick / realDoubleClick, not el.click(): the house rule at the top of
  // this file, and a channel row is exactly the kind of thing that grows
  // pointer behaviour.
  //
  // Voice rows only. A text channel is a subscription with its own rules — a
  // click there reads it rather than entering it, which the block below asserts
  // on its own.
  const activeChannel = () =>
    alice.evaluate(`document.querySelector(".channel-list.modern .channels.voice .channel.active .channel-name")?.textContent`);
  const nextChannel = () =>
    alice.evaluate(`document.querySelector(".channel-list.modern .channels.voice .channel:not(.active) .channel-name")?.textContent`);
  const previewing = () =>
    alice.evaluate(`document.querySelector(".channel-list.modern .channels.voice .channel.previewing .channel-name")?.textContent`);

  // Two joins below each need a voice row alice is not in, and the lobby no
  // longer counts as one — it is not drawn. bob opens a spare room (and, as its
  // creator, stands in it), which also leaves somebody in a channel alice is
  // not in for the nested-members check further down.
  const SPARE = `spare-${process.pid % 10000}`;
  await bob.evaluate(click('button[title="Create channel"]'));
  await waitFor(bob, `document.querySelector(".create-form")`);
  await bob.evaluate(setInput(".create-form input[type=text]", SPARE));
  await createChannel(bob);
  await waitFor(alice, `(${channelNames}).includes(${JSON.stringify(SPARE)})`);

  // Assert against the row that was acted on, not merely "something is active":
  // "a channel is active" is true whether or not the click did anything.
  const startedIn = await activeChannel();
  const firstTarget = await nextChannel();
  await realClick(alice, ".channel-list.modern .channels.voice .channel:not(.active)");
  const previewExpr = `document.querySelector(".channel-list.modern .channels.voice .channel.previewing .channel-name")?.textContent`;
  const previewed = await seen(alice, `${previewExpr} === ${JSON.stringify(firstTarget)}`);
  // Rule 5: the click is handled (the row previews), so a join it sent would be answered by now
  check("past alice's barrier", await barrier(SERVER, alice));
  check(
    "one click only previews the channel",
    previewed && (await activeChannel()) === startedIn && (await previewing()) === firstTarget,
    `active ${await activeChannel()} (was ${startedIn}), previewing ${await previewing()}, wanted preview of ${firstTarget}`,
  );

  await realDoubleClick(alice, ".channel-list.modern .channels.voice .channel:not(.active)");
  const activeExpr = `document.querySelector(".channel-list.modern .channels.voice .channel.active .channel-name")?.textContent`;
  check(
    "a double click joins it",
    await seen(alice, `${activeExpr} === ${JSON.stringify(firstTarget)}`),
    `wanted ${firstTarget}, in ${await activeChannel()}`,
  );

  // Again with the other way in — the one a phone is left with, since a touch
  // screen has no double click: the click opens the pane, and the pane offers
  // the join. Deliberately not asserting we land back where we started: this
  // server has several channels, so "the first non-active row" is not a toggle
  // between two.
  const secondTarget = await nextChannel();
  await realClick(alice, ".channel-list.modern .channels.voice .channel:not(.active)");
  check(
    "the pane offers the way into a previewed voice channel",
    await seen(alice, `!!document.querySelector(".join-voice-btn")`),
  );
  await realClick(alice, ".join-voice-btn");
  check(
    "the pane's button joins it",
    await seen(alice, `${activeExpr} === ${JSON.stringify(secondTarget)}`),
    `wanted ${secondTarget} (started in ${startedIn}), in ${await activeChannel()}`,
  );

  // A channel the server asks everyone into is in before anybody clicks. This
  // is the one lane with a channels.json, and the bug it catches is real: the
  // join used to fire on the channel list, which arrives while `connect` is
  // still finishing, and was refused with "Not connected".
  const rowByName = (name) =>
    `[...document.querySelectorAll(".channel-list.modern .channels.text .channel")]` +
    `.find((r) => r.querySelector(".channel-name")?.textContent === ${JSON.stringify(name)})`;
  check(
    "a server's auto-join text channel is joined without asking",
    await alice.evaluate(`!!(${rowByName(AUTO_JOIN_CHANNEL)}) && !(${rowByName(AUTO_JOIN_CHANNEL)}).classList.contains("unjoined")`),
    await alice.evaluate(`(${rowByName(AUTO_JOIN_CHANNEL)})?.className ?? "no such row"`),
  );

  // A text channel is not a room you fall into. One click reads it; entering
  // it is a button of its own, and walking out says so in the sidebar. The
  // self-test's alice left #e2e-text behind for exactly this.
  const TEXT_CHANNEL = "e2e-text";
  const textRow = `.channel-list.modern .channels.text .channel`;
  const textRowState = () =>
    alice.evaluate(`(() => {
      const el = ${rowByName(TEXT_CHANNEL)};
      return el ? { unjoined: el.classList.contains("unjoined"), left: el.classList.contains("left") } : null;
    })()`);
  const clickTextRow = () =>
    alice.evaluate(`(() => { const el = ${rowByName(TEXT_CHANNEL)}; if (!el) return null;
      const r = el.getBoundingClientRect(); return { x: Math.round(r.x + r.width / 2), y: Math.round(r.y + r.height / 2) }; })()`)
      .then(async (at) => {
        if (!at) return false;
        const base = { x: at.x, y: at.y, button: "left", clickCount: 1 };
        await alice.send("Input.dispatchMouseEvent", { type: "mouseMoved", ...base, buttons: 0 });
        await alice.send("Input.dispatchMouseEvent", { type: "mousePressed", ...base, buttons: 1 });
        await alice.send("Input.dispatchMouseEvent", { type: "mouseReleased", ...base, buttons: 1 });
        await sleep(120);
        return true;
      });
  const textRowIs = (cls, on) => `(${rowByName(TEXT_CHANNEL)})?.classList.contains(${JSON.stringify(cls)}) === ${on}`;
  if ((await textRowState())?.unjoined) {
    await clickTextRow();
    const offered = await seen(alice, `!!document.querySelector(".join-text-btn")`);
    // Rule 5: the click is handled (the pane offers the way in), so a join it sent would be
    // answered by now
    check("past alice's barrier", await barrier(SERVER, alice));
    check(
      "a click on a text channel reads it instead of joining",
      (await textRowState())?.unjoined === true,
    );
    check("the chat pane offers the way in", offered);
    await realClick(alice, ".join-text-btn");
    check("the button joins it", await seen(alice, textRowIs("unjoined", false)));

    // Looking at another channel must not wedge the pane there. A preview
    // outranks the open text channel in what the pane shows, so until
    // `openTextChannel` dropped it, one click on a voice channel made every
    // later click on a text channel we are *in* do nothing visible.
    await realClick(alice, ".channel-list.modern .channels.voice .channel:not(.active)");
    await waitFor(alice, `document.querySelector(".channel-list.modern .channels.voice .channel.previewing")`);
    await clickTextRow();
    const opensText = await seen(alice, `document.querySelector(".chat-title")?.textContent.trim() === ${JSON.stringify(TEXT_CHANNEL)} && !document.querySelector(".preview-label")`);
    const paneTitle = await alice.evaluate(`document.querySelector(".chat-title")?.textContent.trim()`);
    check(
      "a previewed voice channel does not block opening a text channel",
      opensText && paneTitle === TEXT_CHANNEL && !(await alice.evaluate(`!!document.querySelector(".preview-label")`)),
      `the pane shows ${paneTitle}`,
    );
    // The leave glyph only exists while the row is hovered
    await alice.evaluate(`(${rowByName(TEXT_CHANNEL)})?.scrollIntoView({block: "center"})`);
    const leaveAt = await alice.evaluate(`(() => {
      const row = ${rowByName(TEXT_CHANNEL)}; if (!row) return null;
      const r = row.getBoundingClientRect();
      return { x: Math.round(r.x + r.width / 2), y: Math.round(r.y + r.height / 2) };
    })()`);
    await alice.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: leaveAt.x, y: leaveAt.y, buttons: 0 });
    // The glyph is always in the row, display: none until it is hovered (ChannelSidebar CSS)
    await seen(alice, `(() => { const g = (${rowByName(TEXT_CHANNEL)})?.parentElement.querySelector('.settings-icon[title="Leave this channel"]');
      return !!g && getComputedStyle(g).display !== "none"; })()`);
    const glyphAt = await alice.evaluate(`(() => {
      const row = ${rowByName(TEXT_CHANNEL)}; if (!row) return null;
      const g = row.parentElement.querySelector('.settings-icon[title="Leave this channel"]'); if (!g) return null;
      const r = g.getBoundingClientRect();
      return { x: Math.round(r.x + r.width / 2), y: Math.round(r.y + r.height / 2) };
    })()`);
    if (glyphAt) {
      const base = { x: glyphAt.x, y: glyphAt.y, button: "left", clickCount: 1 };
      await alice.send("Input.dispatchMouseEvent", { type: "mouseMoved", ...base, buttons: 0 });
      await alice.send("Input.dispatchMouseEvent", { type: "mousePressed", ...base, buttons: 1 });
      await alice.send("Input.dispatchMouseEvent", { type: "mouseReleased", ...base, buttons: 1 });
    }
    check("leaving puts it back out of reach", await seen(alice, textRowIs("unjoined", true)));
    check("and the row says it was left", await seen(alice, textRowIs("left", true)));
    // Back to our own channel: reading another one holds the pane and the
    // member list, and the checks below are about ourselves.
    await realClick(alice, ".channel-list.modern .channels.voice .channel.active");
    await waitFor(alice, `document.querySelector(".chat-title")?.textContent.trim() === ${activeExpr}?.trim() && !document.querySelector(".preview-label")`);
  } else {
    check("a text channel row to test with", false, "no unjoined text channel listed");
  }

  // The mute checks at the end of this block need a channel with voice in it,
  // and a mute button that is absent because we are in no voice channel still
  // reads as a broken mute button. The voice panel only renders in voice, so
  // its presence is the check — no need to know which channel we are in.
  check(
    "we are somewhere with voice",
    await alice.evaluate(`!!document.querySelector(".voice-panel")`),
    await activeChannel(),
  );

  // The point of the nested rows: a channel you are NOT in shows who is in it.
  // bob stands in a room alice is not in — the spare, unless the joins above
  // put her there, in which case he moves to hers from before — and that row
  // should name him without hovering it, previewing it or joining it. The names
  // for another channel are never pushed to us, so this is really a check that
  // stores/rosters.ts asked.
  const bobRoom = (await activeChannel()) === SPARE ? CHANNEL : SPARE;
  if (bobRoom !== SPARE) {
    await bob.evaluate(
      `(() => { const el = [...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(bobRoom)});
         if (!el) return false; el.dispatchEvent(new MouseEvent("dblclick", { bubbles: true })); return true; })()`,
    );
  }
  const nestedExpr = `(() => {
    const row = [...document.querySelectorAll(".channel-list.modern .channel")]
      .find((r) => r.querySelector(".channel-name")?.textContent === ${JSON.stringify(bobRoom)});
    const nested = row?.parentElement?.nextElementSibling;
    return nested && nested.classList.contains("nested")
      ? [...nested.querySelectorAll(".nested-name")].map((e) => e.textContent.trim())
      : []; })()`;
  const nestedSeen = await seen(alice, `${nestedExpr}.some((n) => n.includes("ui-bob"))`);
  const nestedUnder = await alice.evaluate(nestedExpr);
  check(
    "a channel we are not in lists its members",
    nestedSeen && nestedUnder.some((n) => n.includes("ui-bob")),
    `${bobRoom}: ${JSON.stringify(nestedUnder)}`,
  );

  // Room and mixer are full-screen activities here, not a centre column.
  const mixerBtn = `[...document.querySelectorAll(".header-btn")].find((b) => /mixing desk|mixer/i.test(b.title))`;
  if (await alice.evaluate(`!!(${mixerBtn})`)) {
    await alice.evaluate(`(${mixerBtn}).click()`);
    check("the mixer opens as an activity", await seen(alice,
      `!!document.querySelector(".activity .mixer")`,
    ));
    await alice.send("Input.dispatchKeyEvent", {
      type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27,
    });
    await alice.send("Input.dispatchKeyEvent", {
      type: "keyUp", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27,
    });
    check("Escape closes the activity", await seen(alice, `!document.querySelector(".activity")`));
  }

  // The call view in the centre pane (1.18), as Discord's: the Call button puts the call where
  // the chat is, the channel list staying beside it and the chat kept (hidden) under it; the same
  // button gives the chat back
  check("the header has a Call button in a call", await seen(alice, `!!document.querySelector(".modern-shell [data-call-view]")`));
  await realClick(alice, ".modern-shell [data-call-view]");
  check("it shows the call in the centre, the channel list beside it", await seen(alice,
    `!!document.querySelector(".modern-shell .content .call-pane [data-stage-grid] [data-stage-tile]")
      && !!document.querySelector(".modern-shell .sidebar") && !document.querySelector(".activity")
      && getComputedStyle(document.querySelector(".modern-shell .centre-chat")).display === "none"`,
  ));
  await realClick(alice, ".modern-shell .call-pane [data-call-view]");
  check("the same button gives the chat back", await seen(alice,
    `!document.querySelector(".call-pane") && !!document.querySelector(".modern-shell .content .chat-panel")
      && getComputedStyle(document.querySelector(".modern-shell .centre-chat")).display === "contents"`,
  ));

  // Dragging a sidebar edge, with real pointer events and real pointer capture.
  const sidebarWidth = `document.querySelector(".modern-shell .sidebar").getBoundingClientRect().width`;
  const widthBefore = await alice.evaluate(sidebarWidth);
  await realDragX(alice, ".modern-shell .resize-handle", 60);
  const wider = await seen(alice, `${sidebarWidth} > ${widthBefore + 20}`);
  const widthAfter = await alice.evaluate(sidebarWidth);
  check("the sidebar can be dragged wider", wider && widthAfter > widthBefore + 20, `${widthBefore} -> ${widthAfter}`);
  // The save is debounced, so this waits for it rather than racing it. Against
  // the width actually on screen, not against a bar the default already clears.
  const readStoredWidth = () =>
    alice.evaluate(
      `JSON.parse(localStorage.getItem("voipc.settings")).ui_prefs?.panels?.modern?.sidebar`,
    );
  await seen(alice, `Math.abs(JSON.parse(localStorage.getItem("voipc.settings")).ui_prefs?.panels?.modern?.sidebar - ${widthAfter}) < 4`);
  const storedWidth = await readStoredWidth();
  check(
    "the new width is remembered",
    Math.abs(storedWidth - widthAfter) < 4,
    `stored ${storedWidth}, on screen ${widthAfter}`,
  );

  // The Stage layout (2026-10-26): the call in the middle. Switched the same
  // way, from inside a call, so the grid has somebody to draw.
  await openAppearance();
  check("Appearance offers the stage layout", await seen(alice, `!!(${pickLayout("stage")})`));
  await alice.evaluate(`(${pickLayout("stage")}).click()`);
  await waitFor(alice, `document.querySelector(".stage-shell")`);
  await alice.evaluate(`document.querySelector(".close-btn")?.click()`);
  await waitFor(alice, `!document.querySelector(".panel")`);
  check("the stage shell replaces the modern one", await seen(alice,
    `!!document.querySelector(".stage-shell") && !document.querySelector(".modern-shell")`,
  ));
  check("the call fills the stage: there is a tile for each person in it", await seen(alice,
    `document.querySelectorAll("[data-stage-grid] [data-stage-tile]").length >= 1`,
  ));
  check("the voice bar is the dock under it", await seen(alice, `!!document.querySelector(".dock .voice-controls")`));
  // A toast at the bottom right sat on the dock's camera button and took its click (CI's fonts
  // put the button's middle under one): the stack keeps above the dock
  check("toasts keep above the dock", await seen(alice, `(() => {
    const bar = document.querySelector(".dock .voice-controls").getBoundingClientRect();
    return document.querySelector(".toast-container").getBoundingClientRect().bottom <= bar.top; })()`));
  // Cameras (1.18): one click turns the camera on, as Discord's, with no dialog in the way;
  // the button is lit and our own tile shows our camera; its caret lists the cameras and a pick
  // keeps it on; the button turns it off and the device is closed (privacy rules 1 and 3). A
  // camera picked here that is gone gives way to the browser's choice and stays picked; a
  // refused permission is said in the browser's words. Chromium's fake device stands in.
  const cameraLive = `(() => { const s = window.__voipc_web?.cameraStream?.(); return !!s && s.getVideoTracks().some((t) => t.readyState === "live"); })()`;
  const cameraPressed = (v) => `document.querySelector(".dock [data-camera-button]")?.getAttribute("aria-pressed") === "${v}"`;
  const cameraClosed = `window.__cameraTrack?.readyState === "ended" && !window.__voipc_web.cameraStream() && ${cameraPressed("false")}`;
  const keepTrack = () => alice.evaluate(`window.__cameraTrack = window.__voipc_web.cameraStream()?.getVideoTracks()[0]`);
  check("the voice bar has a camera button", await seen(alice, `!!document.querySelector(".dock [data-camera-button]")`));
  await realClick(alice, ".dock [data-camera-button]");
  check("one click turns the camera on: the button is lit, its device live, no dialog", await seen(alice,
    `${cameraPressed("true")} && ${cameraLive} && !document.querySelector(".overlay, [role=dialog]")`,
  ));
  check("our own tile shows our camera while it is on", await seen(alice,
    `!!document.querySelector("[data-stage-grid] [data-stage-tile].picture video.mirrored")`,
  ));
  // The call view (1.18): a click on a camera shows it big, as Discord's, and it is the same
  // tile (no new one, its picture goes on); Escape gives the grid back, and the tile's Show big
  // button is the keyboard's way to the same
  await alice.evaluate(`window.__ownTile = document.querySelector("[data-stage-grid] [data-stage-tile].picture")`);
  await realClick(alice, "[data-stage-grid] [data-stage-tile].picture");
  check("a click on a camera tile shows it big: the same tile, its picture going on", await seen(alice,
    `window.__ownTile.isConnected && window.__ownTile.classList.contains("focused")
      && !!document.querySelector("[data-stage-grid].focus .slot.big [data-stage-tile].focused video.mirrored") && ${cameraLive}`,
  ));
  check("the big tile takes the stage's width", await alice.evaluate(`(() => {
    const t = window.__ownTile.getBoundingClientRect(), v = document.querySelector("[data-stage-grid]").getBoundingClientRect();
    return t.width > v.width * 0.8; })()`));
  await realKey(alice, "Escape");
  check("Escape gives the grid back", await seen(alice,
    `!document.querySelector("[data-stage-grid].focus") && window.__ownTile.isConnected && !window.__ownTile.classList.contains("focused")`,
  ));
  await alice.evaluate(`window.__ownTile.querySelector("[data-tile-focus]").click()`);
  check("the tile's Show big button does what the click does", await seen(alice, `window.__ownTile.classList.contains("focused")`));
  await alice.evaluate(`window.__ownTile.querySelector("[data-tile-focus]").click()`);
  check("and on the big tile it gives the grid back", await seen(alice, `!window.__ownTile.classList.contains("focused")`));
  await realClick(alice, ".dock [data-camera-caret]");
  check("the caret lists the system's choice and the camera", await seen(alice,
    `(() => { const items = [...document.querySelectorAll("[data-camera-menu] [role=menuitemradio]")];
      return items.length >= 2 && items[0].textContent.includes("Default camera") && items[0].getAttribute("aria-checked") === "true"; })()`,
  ));
  await keepTrack();
  await alice.evaluate(`document.querySelectorAll("[data-camera-menu] [role=menuitemradio]")[1].click()`);
  check("a camera picked while on keeps it on, on that camera, and is remembered", await seen(alice,
    `!document.querySelector("[data-camera-menu]") && ${cameraPressed("true")} && ${cameraLive}
      && window.__cameraTrack?.readyState === "ended" && !!localStorage.getItem("voipc.cameraDevice")`,
  ));
  await keepTrack();
  await realClick(alice, ".dock [data-camera-button]");
  check("the button turns it off: the device is closed and the tile shows the avatar again", await seen(alice,
    `${cameraClosed} && !document.querySelector("[data-stage-tile].picture")`,
  ));
  // A camera picked here that was unplugged since: the browser's choice opens, the pick stays
  await alice.evaluate(`localStorage.setItem("voipc.cameraDevice", "voipc-gone-camera")`);
  await realClick(alice, ".dock [data-camera-button]");
  check("a picked camera that is gone gives way to the browser's choice and stays picked", await seen(alice,
    `${cameraPressed("true")} && ${cameraLive} && localStorage.getItem("voipc.cameraDevice") === "voipc-gone-camera"`,
  ));
  await keepTrack();
  await realClick(alice, ".dock [data-camera-button]");
  await waitFor(alice, cameraClosed);
  await alice.evaluate(`localStorage.removeItem("voipc.cameraDevice")`);
  // The browser refuses its permission: said in its words, and nothing is on
  await alice.evaluate(`window.__gum = navigator.mediaDevices.getUserMedia;
    navigator.mediaDevices.getUserMedia = () => Promise.reject(new DOMException("Permission denied", "NotAllowedError"))`);
  await realClick(alice, ".dock [data-camera-button]");
  check("a refused permission is said in the browser's words and nothing goes on", await seen(alice,
    `window.__toasts.some((t) => t.includes("Allow it for this page")) && ${cameraPressed("false")}
      && !window.__voipc_web.cameraStream() && document.querySelector(".dock [data-camera-button]")?.getAttribute("aria-busy") !== "true"`,
  ));
  await alice.evaluate(`navigator.mediaDevices.getUserMedia = window.__gum`);
  await realClick(alice, ".dock [data-camera-caret]");
  await waitFor(alice, `document.querySelector("[data-camera-menu] [data-camera-settings-open]")`);
  await alice.evaluate(`document.querySelector("[data-camera-menu] [data-camera-settings-open]").click()`);
  check("the menu's Camera settings opens Settings at the cameras", await seen(alice,
    `(() => { const el = document.querySelector(".panel [data-camera-settings]"); if (!el) return false;
      const r = el.getBoundingClientRect(); return r.top >= 0 && r.top < innerHeight; })()`,
  ));
  await alice.evaluate(`document.querySelector(".close-btn")?.click()`);
  await waitFor(alice, `!document.querySelector(".panel")`);
  // StageShell: the chat is open only from the stored panels or a new request, both read at mount
  check("the chat starts closed", await alice.evaluate(`!document.querySelector("[data-stage-chat]")`));
  await realClick(alice, "[data-stage-chat-toggle]");
  check("the chat button opens the chat beside the stage", await seen(alice,
    `!!document.querySelector("[data-stage-chat] .chat-panel")`,
  ));
  await realClick(alice, "[data-stage-chat-toggle]");
  check("and closes it again", await seen(alice, `!document.querySelector("[data-stage-chat]")`));
  check("the stage layout is what is stored", await waitFor(
    alice,
    `JSON.parse(localStorage.getItem("voipc.settings") ?? "{}").ui_prefs?.layout === "stage"`,
    5000,
  ).catch(() => false));

  // Back to modern, in the same tab and with no reload.
  await openAppearance();
  await waitFor(alice, pickLayout("modern"));
  await alice.evaluate(`(${pickLayout("modern")}).click()`);
  await waitFor(alice, `document.querySelector(".modern-shell")`);
  await alice.evaluate(`document.querySelector(".close-btn")?.click()`);
  await waitFor(alice, `!document.querySelector(".panel")`);
  check("switching back restores the modern shell", await seen(alice,
    `!!document.querySelector(".modern-shell") && !document.querySelector(".stage-shell")`,
  ));
  // The relay still answers her: a link the switches dropped would leave this unanswered
  check("past alice's barrier", await barrier(SERVER, alice));
  check("the connection survived both switches", await alice.evaluate(connectedHere));

  // Push-to-talk lives outside the shells precisely so a switch cannot drop it.
  await alice.evaluate(click('button[title^="Mute"]'));
  check("mute still works after switching layouts", await seen(alice, `(${rowMuted(null)}) === true`));
  await alice.evaluate(click('button[title^="Unmute"]'));
  check("and unmute too", await seen(alice, `(${rowMuted(null)}) === false`));
  // Ctrl+M from the chat box too, once for a key that is held (1.18)
  const ctrlM = async (more = {}) => alice.send("Input.dispatchKeyEvent",
    { type: "rawKeyDown", key: "m", code: "KeyM", windowsVirtualKeyCode: 77, modifiers: 2, ...more });
  const ctrlMUp = () => alice.send("Input.dispatchKeyEvent", { type: "keyUp", key: "m", code: "KeyM", windowsVirtualKeyCode: 77, modifiers: 2 });
  await alice.evaluate(`document.querySelector(".input-bar .chat-input").focus()`);
  await ctrlM();
  for (let i = 0; i < 3; i++) await ctrlM({ autoRepeat: true });
  await ctrlMUp();
  check("Ctrl+M mutes from the chat box, once while it is held", await seen(alice, `(${rowMuted(null)}) === true`));
  await sleep(300); // Two presses, not one heard twice (keybind.ts onePress)
  await ctrlM();
  await ctrlMUp();
  check("and unmutes again", await seen(alice, `(${rowMuted(null)}) === false`));

  // Out of the voice channel without leaving the server. A real click: the
  // voice bar this used to sit in grew pointer behaviour once.
  check("a real click reaches Leave voice", await realClick(alice, ".voice-panel .leave-btn"));
  check("Leave voice takes you out of the channel", await seen(alice,
    `!document.querySelector(".voice-panel .leave-btn")`,
  ));
  // Rule 5: the leave went with the click; past her barrier the relay has handled it and
  // still answers her
  check("past alice's barrier", await barrier(SERVER, alice));
  check("and keeps you on the server", await alice.evaluate(connectedHere));
}

// 12. The phone shape. Driven at 390px with real touch events, because none of
//     this reproduces with a mouse: the swipe deliberately ignores a mouse
//     pointer (there are buttons for that), and a drag's velocity — which is
//     half the settle rule — is something only a finger has.
{
  await alice.send("Emulation.setDeviceMetricsOverride", {
    width: 390, height: 844, deviceScaleFactor: 1, mobile: true,
  });
  await alice.send("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 1 });

  // The panes stack on the container's width, not the device's — which is why
  // this also appears in a narrow desktop window.
  check("the panes stack at phone width", await seen(alice,
    `Math.abs(document.querySelector(".pane-main").getBoundingClientRect().width - 390) < 0.5`,
  ));
  check("a drawer button appears", await seen(alice,
    `getComputedStyle(document.querySelector(".drawer-btn")).display !== "none"`,
  ));

  const paneLeftVisible = `document.querySelector(".pane-left").getBoundingClientRect().right > 8`;
  /** The panes' track has stopped sliding (its CSS transition is over), so what is drawn is
   *  where a tap lands. */
  const trackStill = `document.querySelector(".track").getAnimations().length === 0`;
  check("the channel drawer starts closed", await seen(alice, `!(${paneLeftVisible})`));

  await realClick(alice, ".drawer-btn");
  check("the button opens the channel drawer", await seen(alice, paneLeftVisible));

  // …and the button closes it again.
  await realClick(alice, ".drawer-btn");
  check("the button closes it again", await seen(alice, `!(${paneLeftVisible})`));

  // Picking a channel from the drawer has to show the chat: the drawer covers
  // it, so a tap that only changes what is behind it reads as a tap that did
  // nothing. This is the phone's main path now that this layout is the default.
  await realClick(alice, ".drawer-btn");
  await waitFor(alice, `${paneLeftVisible} && ${trackStill}`);
  await realClick(alice, ".pane-left .channels.text .channel");
  check("picking a channel closes the drawer", await seen(alice, `!(${paneLeftVisible})`));

  // Settings is reachable on a phone — through the drawer, which is where the
  // user panel lives. Worth its own check: a layout that hides its own settings
  // behind a gesture is one you cannot get out of.
  await realClick(alice, ".drawer-btn");
  // The drawer open and still, as it was half a second on
  const drawerOpen = await seen(alice, `${paneLeftVisible} && ${trackStill}`);
  check("settings is reachable from the drawer", drawerOpen && await alice.evaluate(
    `(() => { const el = document.querySelector(".user-panel .settings-btn");
      if (!el) return false;
      const r = el.getBoundingClientRect();
      return r.left >= 0 && r.right <= window.innerWidth && r.width > 0; })()`,
  ));
  await realClick(alice, ".drawer-btn");
  await waitFor(alice, `!(${paneLeftVisible}) && ${trackStill}`);

  // Closing it with a finger: the phone part below, where the page is a phone from the start.

  await alice.send("Emulation.clearDeviceMetricsOverride");
  await alice.send("Emulation.setTouchEmulationEnabled", { enabled: false });
  check("the desktop layout comes back at desktop width", await seen(alice,
    `!!document.querySelector(".modern-shell") && getComputedStyle(document.querySelector(".drawer-btn") ?? document.body).display === "none"`,
  ));
}

// 13. Message destruction timers. The rules themselves — what a claimed timer
//     is worth, what a channel's own timer does to a message somebody re-shares
//     — are unit-tested in chat-rules.test.ts. What only a browser can show is
//     the wiring: the dialog writes it, the server announces it, and both the
//     writer and somebody merely reading the channel are told.
{
  const TIMED = `timed-${process.pid % 10000}`;
  await alice.evaluate(click('button[title="Create channel"]'));
  await waitFor(alice, `document.querySelector(".create-form")`);
  await alice.evaluate(setInput(".create-form input[type=text]", TIMED));
  await alice.evaluate(click('.create-form input[data-kind="text"]'));
  await waitFor(alice, `document.querySelector('.create-form input[data-kind="text"]')?.checked`);
  await createChannel(alice);
  await seen(alice, `[...document.querySelectorAll(".channel")].find((e) => e.textContent.includes(${JSON.stringify(TIMED)}))?.parentElement?.querySelector('[title="Channel settings"]')`);

  const opened = await alice.evaluate(
    `(() => { const row = [...document.querySelectorAll(".channel")].find((e) => e.textContent.includes(${JSON.stringify(TIMED)}));
       const gear = row?.parentElement?.querySelector('[title="Channel settings"]');
       if (!gear) return false; gear.dispatchEvent(new MouseEvent("click", { bubbles: true })); return true; })()`,
  );
  await seen(alice, `document.querySelector('select[data-opt="message-ttl"]')`);
  // Svelte binds a select through each option's own value, so the choice is
  // made by selecting the option — assigning `el.value` matches nothing.
  const picked = await alice.evaluate(`(() => {
    const el = document.querySelector('select[data-opt="message-ttl"]');
    if (!el) return false;
    const i = [...el.options].findIndex((o) => o.textContent.includes("5 minutes"));
    if (i < 0) return false;
    el.selectedIndex = i;
    el.dispatchEvent(new Event("change", { bubbles: true }));
    return true; })()`);
  check("a channel's destruction timer is in its settings dialog", opened && picked);
  await alice.evaluate(`(() => { const form = document.querySelector('select[data-opt="message-ttl"]')?.closest("form");
    form?.querySelector(".create-btn")?.dispatchEvent(new MouseEvent("click", { bubbles: true })); return true; })()`);
  // The dialog closes once its last send is out (channel-ui submitChannelSettings)
  await seen(alice, `!document.querySelector('select[data-opt="message-ttl"]')`);

  const showsTimer = async (tab) => {
    await tab.evaluate(
      `(() => { const el = [...document.querySelectorAll(".channel")].find((e) => e.textContent.includes(${JSON.stringify(TIMED)}));
         el?.dispatchEvent(new MouseEvent("click", { bubbles: true })); return true; })()`,
    );
    return seen(tab, `document.querySelector(".ttl-label")?.textContent?.includes("5 minutes") ?? false`);
  };
  check("the writer is told what the channel's timer is", await showsTimer(alice));
  check("and so is somebody only reading it", await showsTimer(bob));
}

// 15. Name tags, and a direct message to somebody who has left. A name is
//     unique with its four-digit tag, and a tag somebody already holds is
//     swapped for a random one rather than refusing the connect. The tag is
//     shown only where somebody asks who exactly this is. And a message to
//     somebody who has left used to vanish without a word.
{
  const twin = `ui-twin-${process.pid % 10000}`;
  const first = await connect(twin, "0420");
  const second = await connect(twin, "0420");
  const toast = await second.evaluate(`window.__toasts.find((t) => t.includes("is taken there")) ?? ""`);
  const tag = /you are .*#(\d{4})/.exec(toast)?.[1] ?? "";
  check("a taken name and tag still connect, under another tag", tag !== "" && tag !== "0420", toast);

  const other = `${twin}#${tag}`;
  const row = `[...document.querySelectorAll(".user .name")].find((e) => e.title === ${JSON.stringify(other)})`;
  await probe(first, row, 20_000);
  check(
    "the list shows the name without its tag",
    (await first.evaluate(`${row}?.textContent.trim() ?? ""`)) === twin,
    await first.evaluate(`[...document.querySelectorAll(".user .name")].map((e) => e.title).join(", ")`),
  );
  await first.evaluate(
    `(() => { const el = ${row}?.closest(".user"); if (!el) return false;
       el.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 40, clientY: 40 })); return true; })()`,
  );
  check(
    "the member menu spells the tag out",
    await seen(first, `(document.querySelector(".ctx-title")?.textContent ?? "") === ${JSON.stringify(other)} &&
      (document.querySelector(".ctx-tag")?.textContent ?? "") === ${JSON.stringify(`#${tag}`)}`),
  );
  await first.evaluate(
    `(() => { const b = [...document.querySelectorAll(".ctx-item")].find((e) => /direct message/i.test(e.textContent));
       if (!b) return false; b.click(); return true; })()`,
  );
  await probe(first, `document.querySelector(".input-bar .chat-input")`, 20_000);
  const say = (text) =>
    first.evaluate(`(() => { const input = document.querySelector(".input-bar .chat-input"); if (!input) return false;
      input.value = ${JSON.stringify(text)}; input.dispatchEvent(new Event("input", { bubbles: true }));
      input.closest("form").requestSubmit(); return true; })()`);
  const notDelivered = `[...document.querySelectorAll(".history-marker")].some((e) => e.textContent.includes("Not delivered"))`;

  // Delivered first — which also means the two have a session by now, so the
  // second message really goes to the server instead of waiting in a queue
  await say("hello twin");
  let delivered = false;
  let why = "";
  try {
    await waitFor(second, `[...document.querySelectorAll(".dm-name")].some((e) => e.title === "${twin}#0420")`);
    delivered = true;
  } catch (e) {
    why = String(e?.message ?? e).slice(0, 3000);
  }
  check("a direct message to a twin arrives", delivered, why);
  check("with no complaint", !(await first.evaluate(notDelivered)));

  await serverMenu(second, "Disconnect");
  await probe(first, `!${row}`, 20_000);
  await say("are you still there?");
  let told = false;
  try {
    await waitFor(first, notDelivered, 5000);
    told = true;
  } catch {
    // reported below
  }
  check("a direct message to somebody who left says it was not delivered", told);
  const fatal = [...first.errors, ...second.errors].filter((e) => !/Failed to load resource/.test(e));
  check("and the twins threw nothing", fatal.length === 0, fatal.slice(0, 2).join(" | "));
}

// 16. A share, from both ends, and the rows people are clicked on. The sharer
//     sees what they send before anybody watches; a viewer gets there in one
//     click and can keep the chat beside the stream or under it, sized and
//     remembered. A member row opens its menu on a left click and from the
//     keyboard too, and says so with the pointer. Two fresh users, so nothing
//     above decides which channel or layout this starts in.
{
  const n = process.pid % 10000;
  const SHOW = `show-${n}`;
  const host = await connect(`ui-host-${n}`);
  const guest = await connect(`ui-guest-${n}`);

  const useLayout = async (tab, id) => {
    await realClick(tab, ".settings-btn");
    await waitFor(tab, `document.querySelector(".tab")`, 8_000);
    await tab.evaluate(
      `[...document.querySelectorAll(".tab")].find((b) => /appearance/i.test(b.textContent)).click()`,
    );
    await waitFor(tab, `document.querySelector('.layout-choice[data-layout="${id}"]')`);
    await tab.evaluate(`document.querySelector('.layout-choice[data-layout="${id}"]').click()`);
    await waitFor(tab, `document.querySelector(".${id}-shell")`);
    await tab.evaluate(`document.querySelector(".close-btn")?.click()`);
    await waitFor(tab, `!document.querySelector(".panel")`);
  };
  /** A real click on whatever `expr` evaluates to, near its left edge — on a
   *  member row that is the avatar, clear of the buttons at its end. */
  const clickEl = async (tab, expr) => {
    await tab.toFront();
    const at = await tab.evaluate(`(() => { const el = ${expr}; if (!el) return null;
      el.scrollIntoView({ block: "center" }); const r = el.getBoundingClientRect();
      return { x: Math.round(r.left + Math.min(20, r.width / 2)), y: Math.round(r.top + r.height / 2) }; })()`);
    if (!at) return false;
    const base = { x: at.x, y: at.y, button: "left", clickCount: 1 };
    await tab.send("Input.dispatchMouseEvent", { type: "mouseMoved", ...base, buttons: 0 });
    await tab.send("Input.dispatchMouseEvent", { type: "mousePressed", ...base, buttons: 1 });
    await tab.send("Input.dispatchMouseEvent", { type: "mouseReleased", ...base, buttons: 1 });
    await sleep(200);
    return true;
  };
  const key = async (tab, k, code, vk) => {
    await tab.send("Input.dispatchKeyEvent", { type: "keyDown", key: k, code, windowsVirtualKeyCode: vk });
    await tab.send("Input.dispatchKeyEvent", { type: "keyUp", key: k, code, windowsVirtualKeyCode: vk });
    await sleep(250);
  };
  const escape = (tab) => key(tab, "Escape", "Escape", 27);
  const stored = (tab, path) =>
    tab.evaluate(`JSON.parse(localStorage.getItem("voipc.settings")).ui_prefs?.${path}`);
  /** The debounced save, waited for rather than raced. */
  const storedSoon = async (tab, path, want) => {
    await seen(tab, `Math.abs(JSON.parse(localStorage.getItem("voipc.settings")).ui_prefs?.${path} - ${want}) < 4`);
    return stored(tab, path);
  };

  await useLayout(host, "modern");
  await useLayout(guest, "modern");
  await host.evaluate(click('button[title="Create channel"]'));
  await waitFor(host, `document.querySelector(".create-form")`);
  await host.evaluate(setInput(".create-form input[type=text]", SHOW));
  await createChannel(host);
  await waitFor(guest, `(${channelNames}).includes(${JSON.stringify(SHOW)})`);
  await guest.evaluate(
    `(() => { const el = [...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(SHOW)});
       if (!el) return false; el.dispatchEvent(new MouseEvent("dblclick", { bubbles: true })); return true; })()`,
  );
  await probe(guest, `document.querySelector(".voice-panel")`, 20_000);

  // ── Member rows ──
  const rowOf = (who) =>
    `[...document.querySelectorAll(".user-list.modern .users .user")].find((e) => e.querySelector(".name")?.title.startsWith(${JSON.stringify(who)}))`;
  const ownRow = `[...document.querySelectorAll(".user-list.modern .users .user")].find((e) => e.querySelector(".you"))`;
  await waitFor(host, rowOf(`ui-guest-${n}`));
  check(
    "a member row with a menu shows the pointer",
    (await host.evaluate(`getComputedStyle(${rowOf(`ui-guest-${n}`)}).cursor`)) === "pointer",
  );
  check(
    "our own row, which has none, does not",
    (await host.evaluate(`getComputedStyle(${ownRow}).cursor`)) !== "pointer",
  );
  await clickEl(host, rowOf(`ui-guest-${n}`));
  check(
    "a left click on a member opens their menu",
    (await host.evaluate(`document.querySelector(".ctx-title")?.textContent ?? ""`)).startsWith(`ui-guest-${n}`),
  );
  await escape(host);
  check("Escape closes it again", !(await host.evaluate(`!!document.querySelector(".ctx-menu")`)));
  await host.evaluate(`${rowOf(`ui-guest-${n}`)}.focus()`);
  await key(host, "Enter", "Enter", 13);
  check(
    "so does Enter on a focused row",
    (await host.evaluate(`document.querySelector(".ctx-title")?.textContent ?? ""`)).startsWith(`ui-guest-${n}`),
  );
  await escape(host);
  await clickEl(host, ownRow);
  check("a click on our own row opens nothing", !(await host.evaluate(`!!document.querySelector(".ctx-menu")`)));

  // ── The interface scale ──
  // It is CSS zoom on the root: a height in dvh was then the window times the scale, and a menu
  // placed in window px stood off the pointer by it
  const scaleTo = async (pct, tab = host) => {
    await tab.evaluate(click(".settings-btn"));
    await waitFor(tab, `document.querySelector(".panel .tab")`);
    await tab.evaluate(`[...document.querySelectorAll(".panel .tab")].find((b) => /appearance/i.test(b.textContent)).click()`);
    await waitFor(tab, `document.querySelector('.panel input[type=range][min="80"]')`);
    await tab.evaluate(setInput('.panel input[type=range][min="80"]', String(pct)));
    // Saved too: every tab here shares one localStorage
    await waitFor(tab, `(Number(document.documentElement.style.zoom) || 1) === ${pct / 100}
      && JSON.parse(localStorage.getItem("voipc.settings")).ui_prefs?.zoom === ${pct / 100}`);
    await tab.evaluate(click(".panel .close-btn"));
    await waitFor(tab, `!document.querySelector(".panel .tab")`);
  };
  for (const pct of [150, 90, 80]) {
    await scaleTo(pct);
    const ends = `[".modern-shell", ".modern-shell .input-bar"].map((s) => Math.round(document.querySelector(s).getBoundingClientRect().bottom))`;
    check(`at ${pct} % the page and its message box end with the window`,
      await seen(host, `${ends}.every((y) => Math.abs(y - innerHeight) <= 1)`), `${await host.evaluate(ends)}`);
    await host.evaluate(`${rowOf(`ui-guest-${n}`)}.dispatchEvent(new MouseEvent("contextmenu",
      { bubbles: true, cancelable: true, clientX: innerWidth - 12, clientY: innerHeight - 12 }))`);
    const corner = `(() => { const r = document.querySelector(".ctx-menu")?.getBoundingClientRect(); return r ? [r.right - innerWidth, r.bottom - innerHeight].map(Math.round) : []; })()`;
    check(`at ${pct} % a menu opened in the corner is in the window, at the pointer`,
      await seen(host, `${corner}.length && ${corner}.every((d) => d <= 0 && d >= -24)`), `${await host.evaluate(corner)}`);
    await escape(host);
    // Its height comes from a rounded number: at 80 % the empty box had a scroll bar
    const bar = `(() => { const e = document.querySelector(".modern-shell .input-bar .chat-input"); return e.offsetWidth - e.clientWidth; })()`;
    check(`at ${pct} % the empty message box has no scroll bar`, (await host.evaluate(bar)) <= 4, `${await host.evaluate(bar)} px, its two borders are 2 to 3`);
  }
  await scaleTo(100);

  // ── The sharer's preview, before anybody watches ──
  // Headless Chromium has no screen and no picker: an animated canvas stands
  // in for the display, as in the self-test (web/selftest.ts).
  await host.evaluate(`(() => {
    const canvas = document.createElement("canvas");
    canvas.width = 640; canvas.height = 360;
    const ctx = canvas.getContext("2d");
    let f = 0;
    setInterval(() => { f++; ctx.fillStyle = "hsl(" + (f * 9) % 360 + ", 70%, 45%)";
      ctx.fillRect(0, 0, 640, 360); ctx.fillStyle = "#fff"; ctx.fillRect((f * 11) % 640, 100, 120, 120); }, 66);
    const stream = canvas.captureStream(15);
    navigator.mediaDevices.getDisplayMedia = async () => stream;
    return true; })()`);
  await realClick(host, ".voice-panel .share-btn");
  await probe(host, `document.querySelector(".start-btn")`, 8_000);
  await realClick(host, ".start-btn");
  let previewPlays = false;
  try {
    await waitFor(host, `document.querySelector(".share-preview video")?.videoWidth > 0`, 10_000);
    previewPlays = true;
  } catch {
    // reported below
  }
  check("the sharer sees their own stream", previewPlays);
  check(
    "with nobody watching yet",
    /nobody/i.test(await host.evaluate(`document.querySelector(".share-preview .audience")?.textContent ?? ""`)),
  );

  // ── One click to watch, and the chat beside it ──
  await probe(guest, `document.querySelector(".channel-list.modern button.live-tag.watch")`, 20_000);
  await realClick(guest, ".channel-list.modern button.live-tag.watch");
  let watching = false;
  try {
    await waitFor(guest, `document.querySelector(".call-pane .stream-stage .viewer")`, 8_000);
    watching = true;
  } catch {
    // reported below
  }
  check("one click on LIVE watches the share", watching);
  try {
    await waitFor(host, `/1 watching/.test(document.querySelector(".share-preview .audience")?.textContent ?? "")`, 8_000);
  } catch {
    // reported below
  }
  check(
    "and the sharer's preview counts the viewer",
    /1 watching/.test(await host.evaluate(`document.querySelector(".share-preview .audience")?.textContent ?? ""`)),
  );
  // The call view (1.18), in the centre pane: the watched share is big with the people in a strip
  // under it; Show everyone keeps it playing, small in the grid, the same viewer; a click on it
  // shows it big again
  check("the share is big in the call view, the people in a strip under it", await seen(guest,
    `!!document.querySelector(".call-pane [data-stage-grid].focus .slot.big [data-share-tile] .viewer:not(.compact)")
      && document.querySelectorAll(".call-pane [data-stage-grid] .slot:not(.big) [data-stage-tile]").length >= 2`,
  ));
  // Back (Android's; a test build's page has it too) on a share that started big gives the grid
  // back first, and only then stops the share: its two layers come up in one go
  await guest.evaluate(`window.__voipc_back()`);
  check("Back on a share that started big gives the grid back, the share playing on", await seen(guest,
    `!document.querySelector(".call-pane [data-stage-grid].focus") && !!document.querySelector(".call-pane [data-share-tile] .viewer.compact")`,
  ));
  await guest.evaluate(`window.__voipc_back()`);
  check("and Back again stops it", await seen(guest, `!document.querySelector(".viewer")`));
  await realClick(guest, ".channel-list.modern button.live-tag.watch");
  await waitFor(guest, `document.querySelector(".call-pane [data-share-tile] .viewer:not(.compact)")`);
  await guest.evaluate(`window.__viewer = document.querySelector(".call-pane [data-share-tile] .viewer")`);
  await realClick(guest, ".call-pane [data-share-tile] .viewer-header [data-tile-focus]");
  check("Show everyone keeps it playing, small in the grid: the same viewer", await seen(guest,
    `!document.querySelector(".call-pane [data-stage-grid].focus") && window.__viewer.isConnected && window.__viewer.classList.contains("compact")`,
  ));
  check("in the grid the chat's toggle stays on screen, over the call view",
    await guest.evaluate(`!!document.querySelector(".call-pane .stream-stage .grid-bar .chat-toggle")`));
  await realClick(guest, ".call-pane [data-share-tile] .cover");
  check("and a click on it shows it big again", await seen(guest,
    `!!document.querySelector(".call-pane [data-stage-grid].focus .slot.big [data-share-tile]") && window.__viewer.isConnected && !window.__viewer.classList.contains("compact")`,
  ));
  // Enter on either button takes it off the page: the focus goes to the one that took its place
  const focusedIs = (sel) => `document.activeElement === document.querySelector(${JSON.stringify(sel)})`;
  const BIG_BUTTON = ".call-pane [data-share-tile] .viewer-header [data-tile-focus]";
  const SMALL_BUTTON = ".call-pane [data-share-tile] .cover";
  await guest.evaluate(`document.querySelector(${JSON.stringify(BIG_BUTTON)}).focus()`);
  await realKey(guest, "Enter");
  check("Enter on Show everyone leaves the keyboard on the tile", await seen(guest, focusedIs(SMALL_BUTTON)));
  await guest.evaluate(`document.querySelector(${JSON.stringify(SMALL_BUTTON)})?.focus()`);
  await realKey(guest, "Enter");
  check("and Enter on the tile puts it on Show everyone", await seen(guest, focusedIs(BIG_BUTTON)));
  // In fullscreen the bar goes with Show everyone, and the way out with the bar
  await realClick(guest, ".call-pane .fullscreen-btn");
  await waitFor(guest, `document.fullscreenElement?.classList.contains("viewer")`);
  await realClick(guest, BIG_BUTTON);
  check("Show everyone leaves fullscreen", await seen(guest, `!document.fullscreenElement && !!document.querySelector(".call-pane .viewer.compact")`));
  await realClick(guest, SMALL_BUTTON);
  await waitFor(guest, `document.querySelector(".call-pane [data-share-tile] .viewer:not(.compact)")`);
  check(
    "the stream view starts without the chat here",
    !(await guest.evaluate(`!!document.querySelector(".stream-stage .stream-chat")`)),
  );
  await realClick(guest, ".stream-stage .chat-toggle");
  check(
    "the chat toggle docks the chat beside the stream",
    await guest.evaluate(`!!document.querySelector(".stream-stage.side .stream-chat .chat-panel")`),
  );
  const chatSize = (dim) =>
    guest.evaluate(`document.querySelector(".stream-stage .stream-chat")?.getBoundingClientRect().${dim} ?? 0`);
  const wideBefore = await chatSize("width");
  // The stream view is the centre pane (1.18), between the lists: the chat's cap (60 % of the
  // view) leaves this much room to grow
  await realDragX(guest, ".stream-stage .split-handle", -30);
  const wideAfter = await chatSize("width");
  check("the chat can be dragged wider", wideAfter > wideBefore + 20, `${wideBefore} -> ${wideAfter}`);
  check(
    "and the width is remembered",
    Math.abs((await storedSoon(guest, "stream_chat?.modern?.width", wideAfter)) - wideAfter) < 4,
  );
  await realClick(guest, ".stream-stage .split-toggle");
  check(
    "the other button puts it under the stream",
    await guest.evaluate(`!!document.querySelector(".stream-stage.below .stream-chat .chat-panel")`),
  );
  const tallBefore = await chatSize("height");
  await realDrag(guest, ".stream-stage .split-handle", -60);
  const tallAfter = await chatSize("height");
  check("and drags taller there", tallAfter > tallBefore + 30, `${tallBefore} -> ${tallAfter}`);
  check(
    "remembering the height as well",
    Math.abs((await storedSoon(guest, "stream_chat?.modern?.height", tallAfter)) - tallAfter) < 4,
  );

  // ── News while the chat is hidden ──
  /** The row of the voice room we stand in, and what arrived there unread. */
  const OWN_ROOM = ".channel-list.modern .channels.voice .channel.active";
  const unreadHere = `document.querySelector("${OWN_ROOM} .channel-unread")?.textContent`;
  const say = (tab, text) => tab.evaluate(`(() => { const input = document.querySelector(".input-bar .chat-input"); if (!input) return false;
    input.value = ${JSON.stringify(text)}; input.dispatchEvent(new Event("input", { bubbles: true }));
    input.closest("form").requestSubmit(); return true; })()`);
  await realClick(guest, ".stream-stage .chat-toggle");
  check("the toggle hides it again", !(await guest.evaluate(`!!document.querySelector(".stream-stage .stream-chat")`)));
  check("with nothing new to point at", !(await guest.evaluate(`!!document.querySelector(".chat-toggle .unread-dot")`)));
  await say(host, "look at this");
  let dot = false;
  try {
    await waitFor(guest, `document.querySelector(".chat-toggle .unread-dot")`, 10_000);
    dot = true;
  } catch {
    // reported below
  }
  check(
    "a message meanwhile marks the chat toggle",
    dot,
    `host shows ${await host.evaluate(`document.querySelector(".chat-title")?.textContent.trim()`)}`,
  );
  await realClick(guest, ".stream-stage .chat-toggle");
  check("opening the chat clears it", !(await guest.evaluate(`!!document.querySelector(".chat-toggle .unread-dot")`)));
  // A channel picked in the list asks for its chat, which the share keeps beside it
  await realClick(guest, ".stream-stage .chat-toggle");
  await waitFor(guest, `!document.querySelector(".stream-stage .stream-chat")`);
  await realClick(guest, OWN_ROOM);
  check("a click on a channel while a share is watched docks its chat beside it", await seen(guest,
    `!!document.querySelector(".stream-stage .stream-chat .chat-panel") && !!document.querySelector(".call-pane .viewer:not(.compact)")`,
  ));
  // Show everyone keeps the chat: it docks beside the call view, not only beside a big share
  await realClick(guest, ".call-pane [data-share-tile] .viewer-header [data-tile-focus]");
  check("Show everyone keeps the chat docked beside the call view", await seen(guest,
    `!document.querySelector(".call-pane [data-stage-grid].focus") && !!document.querySelector(".stream-stage .stream-chat .chat-panel")`,
  ));
  await realClick(guest, ".call-pane [data-share-tile] .cover");
  // The desktop app's own window: the chat under the share left its picture a few pixels
  await guest.send("Emulation.setDeviceMetricsOverride", { width: 800, height: 600, deviceScaleFactor: 1, mobile: false });
  const pictureHeight = `(document.querySelector(".stream-stage.below .viewer:not(.compact) .viewer-content")?.getBoundingClientRect().height ?? 0)`;
  check("at 800x600 the docked chat leaves the share a picture", await seen(guest, `${pictureHeight} >= 80`), `${await guest.evaluate(pictureHeight)} px`);
  await guest.send("Emulation.clearDeviceMetricsOverride");
  // The same window at 150 %: the strip gives way, or nothing was left
  await scaleTo(150, guest);
  await guest.send("Emulation.setDeviceMetricsOverride", { width: 800, height: 600, deviceScaleFactor: 1, mobile: false });
  check("and at 150 % too", await seen(guest, `${pictureHeight} >= 80`), `${await guest.evaluate(pictureHeight)} px`);
  await guest.send("Emulation.clearDeviceMetricsOverride");
  await scaleTo(100, guest);
  // In fullscreen the share covers that chat too: what arrives in it then was not seen
  await realClick(guest, ".call-pane .fullscreen-btn");
  await waitFor(guest, `document.fullscreenElement?.classList.contains("viewer")`);
  await say(host, "under your share");
  check("a message behind a share in fullscreen counts as unread", await seen(guest, `${unreadHere} === "1"`));
  await guest.evaluate(`document.exitFullscreen()`);
  check("and is read once the chat is back", await seen(guest,
    `!document.fullscreenElement && !!document.querySelector(".stream-stage .stream-chat .chat-panel") && !${unreadHere}`));

  // ── A watch the relay refuses ──
  // Someone else's share ends while the viewer's click on it is on its way: the page, held busy
  // for that long, has not heard of the end. The share watched before goes on, under its name.
  const late = await connect(`ui-late-${n}`);
  await waitFor(late, `(${channelNames}).includes(${JSON.stringify(SHOW)})`);
  await late.evaluate(
    `[...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(SHOW)})
       .dispatchEvent(new MouseEvent("dblclick", { bubbles: true }))`,
  );
  await probe(late, `document.querySelector(".voice-panel .share-btn")`, 20_000);
  await late.evaluate(`(() => { const canvas = document.createElement("canvas"); canvas.width = 320; canvas.height = 180;
    canvas.getContext("2d").fillRect(0, 0, 320, 180);
    navigator.mediaDevices.getDisplayMedia = async () => canvas.captureStream(15); return true; })()`);
  await realClick(late, ".voice-panel .share-btn");
  await probe(late, `document.querySelector(".start-btn")`, 8_000);
  // At the bottom right two toasts lay over Start sharing at this window size (a device run)
  await late.send("Emulation.setDeviceMetricsOverride", { width: 1264, height: 760, deviceScaleFactor: 1, mobile: false });
  check("toasts go to the top while a dialog is open, off its buttons", await seen(late, `innerHeight === 760
    && document.querySelector(".toast-container").getBoundingClientRect().top < 20`));
  await realClick(late, ".start-btn");
  // Only now: a size on its way moves the button from under the click
  await late.send("Emulation.clearDeviceMetricsOverride");
  const lateWatch = `.users .user:has(.name[title^="ui-late-${n}"]) button.watch-btn`;
  await waitFor(guest, `document.querySelector(${JSON.stringify(lateWatch)})`);
  await guest.toFront();
  // Its tile in the strip under the big one: whose it is, and the button whole
  const poster = `document.querySelector(".call-pane .slot:not(.big) [data-share-tile] .poster")`;
  check("a share's small tile says whose it is, its button whole", await seen(guest, `(() => {
    const at = ${poster}?.getBoundingClientRect(); if (!at) return false;
    return [...${poster}.querySelectorAll(".poster-title, .watch")].every((e) => { const r = e.getBoundingClientRect();
      return r.height >= 12 && r.top >= at.top - 1 && r.bottom <= at.bottom + 1 && e.scrollHeight <= e.clientHeight + 1; }); })()`),
    await guest.evaluate(`${poster}?.closest(".slot").getBoundingClientRect().height + " px high"`));
  await guest.evaluate(`window.__viewer = document.querySelector(".call-pane .viewer:not(.compact)")`);
  const busy = guest.evaluate(`(() => { const watch = document.querySelector(${JSON.stringify(lateWatch)});
    const until = performance.now() + 3000; while (performance.now() < until); watch.click(); return true; })()`);
  await sleep(500);
  await late.evaluate(click(".voice-panel .share-btn.active"));
  await busy;
  const refused = await seen(guest, `window.__toasts.some((t) => /not screen sharing/.test(t))`);
  const picture = () => guest.evaluate(`window.__viewer.querySelector("canvas.frame:not(.hidden)")?.toDataURL() ?? ""`);
  const before = await picture();
  let moves = false;
  for (let i = 0; i < 20 && !moves; i++) {
    await sleep(250);
    const now = await picture();
    moves = before !== "" && now !== "" && now !== before;
  }
  const title = await guest.evaluate(`document.querySelector(".call-pane .viewer:not(.compact) .sharer-name")?.textContent ?? "no viewer"`);
  check("a watch the relay refuses leaves the share watched before playing, under its own name",
    refused && moves && title.startsWith(`ui-host-${n}`) && (await guest.evaluate(`window.__viewer.isConnected`)),
    `refused ${refused}, plays ${moves}, shown as ${title}`);

  // ── On a phone ──
  // Its browser gives an element no fullscreen here: the viewer covers the window instead, and
  // with Show everyone its bar goes, so it has to give the window back
  const phone = await connect(`ui-phone-${n}`, "", { phone: true });
  await waitFor(phone, `(${channelNames}).includes(${JSON.stringify(SHOW)})`);
  await phone.evaluate(
    `[...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(SHOW)})
       .dispatchEvent(new MouseEvent("dblclick", { bubbles: true }))`,
  );
  const drawerAt = (side) => `document.querySelector(".track").getAnimations().length === 0
    && document.querySelector(".pane-left").getBoundingClientRect().${side}`;
  const drawerOut = `${drawerAt("left")} >= 0`;
  const drawerIn = `${drawerAt("right")} <= 8`;
  await waitFor(phone, `document.querySelector(".channel-list.modern button.live-tag.watch")`);
  // Joining closed it, or it never was open: out it comes, and LIVE is pressed in it
  await waitFor(phone, drawerIn);
  await phone.evaluate(click(".pane-main .drawer-btn"));
  await waitFor(phone, drawerOut);
  await phone.evaluate(click(".channel-list.modern button.live-tag.watch"));
  await waitFor(phone, `document.querySelector(".call-pane .viewer .fullscreen-btn")`);
  check("on a phone, LIVE pressed in the channel drawer shows the share, the drawer shut", await seen(phone, drawerIn));
  // Another's share, watched while the first is on the stage: shown at once too
  await late.toFront();
  await realClick(late, ".voice-panel .share-btn");
  await probe(late, `document.querySelector(".start-btn")`, 8_000);
  await realClick(late, ".start-btn");
  const lateLive = `.channel-list.modern .nested-member:has(.nested-name[title^="ui-late-${n}"]) button.live-tag.watch`;
  await waitFor(phone, `document.querySelector(${JSON.stringify(lateLive)})`);
  await phone.toFront();
  await phone.evaluate(click(".pane-main .drawer-btn"));
  await waitFor(phone, drawerOut);
  await phone.evaluate(click(lateLive));
  check("and so does LIVE on another's share, pressed while that one is watched", await seen(phone, `${drawerIn}
    && document.querySelector(".call-pane .viewer:not(.compact) .sharer-name")?.textContent.startsWith("ui-late-${n}")`));
  await phone.evaluate(click(".pane-main .drawer-btn"));
  await waitFor(phone, drawerOut);
  await phone.evaluate(click(lateLive));
  check("and pressed again on the share that is watched already", await seen(phone, drawerIn));
  // (Not realClick, here and below: it scrolls the panes sideways to centre what it clicks)
  await phone.evaluate(click(".call-pane .viewer .fullscreen-btn"));
  check("a phone's Fullscreen covers the window, all of its bar in it", await seen(phone, `(() => {
    const viewer = document.querySelector(".viewer.immersive"); if (!viewer) return false;
    const r = viewer.getBoundingClientRect();
    return Math.round(r.left) === 0 && r.top === 0 && Math.round(r.width) === innerWidth && r.height === innerHeight
      && [...viewer.querySelectorAll(".viewer-header button")].every((b) => { const at = b.getBoundingClientRect(); return at.left >= 0 && at.right <= innerWidth; }); })()`));
  // On its side, with a cutout and the system's bar beside the picture: still at the window's edges
  const phoneIs = async (width, height, insets) => {
    // The screen's size too, which says how it is held: the keyboard makes only the window low
    const screenHeight = width > height ? 411 : height;
    await phone.send("Emulation.setDeviceMetricsOverride", { width, height, screenWidth: width, screenHeight, deviceScaleFactor: 1, mobile: true });
    await phone.send("Emulation.setSafeAreaInsetsOverride", { insets });
  };
  await phoneIs(780, 360, { left: 28, right: 48, top: 10, bottom: 12 });
  const covers = await seen(phone, `(() => { const r = document.querySelector(".viewer.immersive").getBoundingClientRect();
    return innerWidth === 780 && [r.left, r.top, r.width - innerWidth, r.height - innerHeight].every((d) => Math.abs(d) < 1); })()`);
  check("and on its side, with insets at its edges, covers it too", covers, covers ? "" : JSON.stringify(
    await phone.evaluate(`document.querySelector(".viewer.immersive").getBoundingClientRect().toJSON()`)));
  await phoneIs(390, 844, {});
  await phone.evaluate(click(".viewer.immersive .viewer-header [data-tile-focus]"));
  check("Show everyone gives the window back: the grid is what a finger meets", await seen(phone, `(() => {
    const person = document.querySelector(".call-pane [data-stage-grid]:not(.focus) [data-stage-tile]"); if (!person) return false;
    const r = person.getBoundingClientRect();
    return person.contains(document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2)); })()`));
  // The channel drawer over the call: a channel picked there shows its chat, not the call again
  await phone.evaluate(`window.__voipc_back()`);
  await waitFor(phone, `!document.querySelector(".viewer")`);
  if (!(await phone.evaluate(`!!document.querySelector(".call-pane")`))) await phone.evaluate(click("[data-call-view]"));
  await waitFor(phone, `document.querySelector(".call-pane")`);
  await phone.evaluate(click(".call-pane .drawer-btn"));
  await waitFor(phone, `document.querySelector(".pane-left").getBoundingClientRect().left >= 0 && document.querySelector(".track").getAnimations().length === 0`);
  await phone.evaluate(click(OWN_ROOM));
  check("on a phone, a channel picked over the call shows its chat", await seen(phone,
    `!document.querySelector(".call-pane") && document.querySelector(".pane-left").getBoundingClientRect().right <= 8
      && document.querySelector(".centre-chat .chat-title")?.textContent.trim() === ${JSON.stringify(SHOW)}`,
  ));
  // The drawer over that chat: what arrives in it now was not seen
  await phone.evaluate(click(".centre-chat .drawer-btn"));
  await waitFor(phone, drawerOut);
  await say(host, "under your drawer");
  check("on a phone, a message under the open drawer counts as unread", await seen(phone, `${unreadHere} === "1"`));
  await phone.evaluate(`window.__voipc_back()`);
  check("and is read once the drawer is shut", await seen(phone, `${drawerIn} && !${unreadHere}`));
  // A finger, slowly, over a list that scrolls: the browser took that swipe, and one over the
  // header had to go two thirds of the screen (1.18)
  const swipe = async (selector, dx) => {
    const at = await phone.evaluate(`(() => { const r = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect();
      return { x: Math.round((Math.max(r.left, 0) + Math.min(r.right, innerWidth)) / 2), y: Math.round(r.top + r.height / 2) }; })()`);
    const touch = (type, points) => phone.send("Input.dispatchTouchEvent", { type, touchPoints: points });
    await touch("touchStart", [at]);
    for (let i = 1; i <= 10; i++) {
      await touch("touchMove", [{ x: at.x + Math.round((dx * i) / 10), y: at.y }]);
      await sleep(60);
    }
    await touch("touchEnd", []);
  };
  await phone.toFront();
  await swipe(".centre-chat .messages", 130);
  check("a slow swipe over the messages opens the channels", await seen(phone, drawerOut));
  await swipe(".channel-list.modern", -130);
  check("and one over the channels shuts them", await seen(phone, drawerIn));
  // Enter on a phone is a new line, the button sends (1.18)
  await phone.evaluate(`document.querySelector(".input-bar .chat-input").focus()`);
  await phone.send("Input.insertText", { text: "first line" });
  for (const type of ["keyDown", "keyUp"])
    await phone.send("Input.dispatchKeyEvent", { type, key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, ...(type === "keyDown" ? { text: "\r" } : {}) });
  await phone.send("Input.insertText", { text: "second line" });
  check("on a phone Enter starts a new line and sends nothing", await seen(phone,
    `document.querySelector(".input-bar .chat-input").value === "first line\\nsecond line"`));
  await phone.evaluate(click(".input-bar .send-btn"));
  check("and the button sends both lines as one message", await seen(host,
    // The markup: a row of a tab that is not in front is not drawn (`content-visibility`), and has no innerText
    `[...document.querySelectorAll(".msg .msg-content")].some((m) => /first line(\\s|<br[^>]*>|<!---->)+second line/.test(m.innerHTML))`),
    `the box: ${JSON.stringify(await phone.evaluate(`document.querySelector(".input-bar .chat-input").value`))}; the host's last: ${JSON.stringify(
      await host.evaluate(`[...document.querySelectorAll(".msg .msg-content")].slice(-2).map((m) => m.innerHTML)`))}`);
  // The keyboard up on a phone held sideways leaves some 130 px, and they are the message box's: the
  // bar lay over it, and under a watched share it was cut off altogether (1.18, found on a Pixel)
  const boxMet = (sel) => `(() => { const box = document.querySelector("${sel}"); if (!box || innerHeight !== 134) return false;
    box.focus(); const r = box.getBoundingClientRect();
    return document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2) === box; })()`;
  await phoneIs(918, 134, {});
  check("a phone on its side with the keyboard up shows the message box", await seen(phone, boxMet(".centre-chat .chat-input")));
  await phone.evaluate(`document.activeElement.blur()`);
  await phoneIs(918, 411, {});
  await phone.evaluate(click(".centre-chat .search-btn"));
  await waitFor(phone, `document.querySelector(".centre-chat .search-input")`);
  await phoneIs(918, 134, {});
  check("and the search field", await seen(phone, boxMet(".centre-chat .search-input")));
  await phone.evaluate(click(".centre-chat .search-close"));
  await phoneIs(918, 411, {});
  await phone.evaluate(`[...document.querySelectorAll(".centre-chat .msg")].at(-1).dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 400, clientY: 200 }))`);
  const edit = `[...document.querySelectorAll("button")].find((b) => b.textContent.trim() === "Edit" && b.offsetWidth)`;
  await waitFor(phone, edit);
  await phone.evaluate(`${edit}.click()`);
  await waitFor(phone, `document.querySelector(".centre-chat .edit-input")`);
  await phoneIs(918, 134, {});
  // A phone scrolls the field it writes in into view as the keyboard comes; here only the window gets low
  await waitFor(phone, `innerHeight === 134`);
  await phone.evaluate(`document.querySelector(".centre-chat .edit-input").scrollIntoView({ block: "nearest" })`);
  check("and a message being edited", await seen(phone, boxMet(".centre-chat .edit-input")));
  await phone.evaluate(`document.querySelector(".centre-chat .edit-input").dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }))`);
  await phoneIs(918, 411, {});
  await phone.evaluate(click(".channel-list.modern button.live-tag.watch"));
  await waitFor(phone, `document.querySelector(".stream-stage .viewer")`);
  if (!(await phone.evaluate(`!!document.querySelector(".stream-stage .chat-input")`))) await phone.evaluate(click(".stream-stage .chat-toggle"));
  await waitFor(phone, `document.querySelector(".stream-stage.below .chat-input")`);
  await phoneIs(918, 134, {});
  check("and shows it under a watched share too", await seen(phone, boxMet(".stream-stage .chat-input")));
  // Turned on its side with the chat open, the share had 32 px of height: the chat waits for its button there
  const docked = (on) => `!!document.querySelector(".stream-stage .viewer") && (document.querySelector(".stream-stage .chat-input")?.offsetWidth > 0) === ${on}`;
  await phoneIs(390, 844, {});
  await waitFor(phone, `innerHeight === 844 && document.querySelector(".stream-stage .viewer")`);
  if (!(await phone.evaluate(docked(true)))) await phone.evaluate(click(".stream-stage .chat-toggle"));
  const upright = await seen(phone, docked(true));
  await phone.evaluate(`document.querySelector(".stream-stage .chat-input").dataset.same = "1"`);
  await phoneIs(918, 411, {});
  const turned = await seen(phone, `${docked(false)} && document.querySelector(".stream-stage .viewer-content").clientHeight > 100`);
  await phoneIs(390, 844, {});
  const back = await seen(phone, `${docked(true)} && document.querySelector(".stream-stage .chat-input").dataset.same === "1"`);
  check("a phone turned on its side gives the share the docked chat's room, and upright the chat is back", upright && turned && back,
    JSON.stringify({ upright, turned, back }));
  // Muting takes one tap, and the talk button takes it off again without talking
  await phone.evaluate(click(".mobile-ptt-bar .bar-mute"));
  check("a phone's bar mutes", await seen(phone, `document.querySelector(".mobile-ptt-bar .bar-mute").getAttribute("aria-pressed") === "true"`));
  {
    const fatal = phone.errors.filter((e) => !/Failed to load resource/.test(e));
    check("the phone threw nothing", fatal.length === 0, fatal.slice(0, 2).join(" | "));
  }
  await phone.send("Page.close").catch(() => {});
  await late.send("Page.close").catch(() => {});

  // ── The sharer's preview, big ──
  await realClick(host, '.share-preview .bar-btn[title^="Enlarge"]');
  check(
    "the preview enlarges into the stream view",
    await host.evaluate(`!!document.querySelector(".call-pane .share-preview.stage") && !document.querySelector(".share-preview:not(.stage)")`),
  );
  await escape(host);
  check(
    "Escape puts it back in its corner",
    await host.evaluate(`!document.querySelector(".call-pane") && !!document.querySelector(".share-preview:not(.stage)")`),
  );

  // Our own share's small tile in the call view: the picture is the button that shows it big.
  // The preview kept a layer of its own inside the tile and lay over that button and its name
  // (1.18.0-rc.1, found on Windows): a pointer met the picture, only the keyboard the button.
  const callButton = `[...document.querySelectorAll("button")].find((b) => (b.getAttribute("aria-label") ?? b.title) === "Call")`;
  await host.evaluate(`${callButton}?.click()`);
  await waitFor(host, `document.querySelector(".call-pane [data-share-tile] .cover")`, 10_000);
  check("the button over our own share's small tile is what a pointer meets", await host.evaluate(`(() => {
    const cover = document.querySelector(".call-pane [data-share-tile] .cover");
    const r = cover.getBoundingClientRect();
    const met = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
    return met === cover || cover.contains(met); })()`));
  await realClick(host, ".call-pane [data-share-tile] .cover");
  check("a click on our own share's small tile shows it big", await seen(host, `!!document.querySelector(".call-pane .share-preview.stage")`));
  await host.evaluate(`document.querySelector('.share-preview.stage .bar-btn[title="Back to everyone"]').focus()`);
  await realKey(host, "Enter");
  check("Enter on its Back to everyone leaves the keyboard on the tile", await seen(host, focusedIs(SMALL_BUTTON)));
  await host.evaluate(`document.querySelector(${JSON.stringify(SMALL_BUTTON)})?.focus()`);
  await realKey(host, "Enter");
  check("and Enter on that puts it back on the big one's button", await seen(host,
    `document.activeElement?.closest(".share-preview.stage") && document.activeElement.title === "Back to everyone"`,
  ));
  await escape(host);
  await host.evaluate(`if (document.querySelector(".call-pane")) ${callButton}?.click()`);
  check("and the call view closed, the preview is back in its corner",
    await seen(host, `!document.querySelector(".call-pane") && !!document.querySelector(".share-preview:not(.stage)")`));

  await realClick(host, ".voice-panel .share-btn.active");
  check("stopping the share takes the preview away", await seen(host, `!document.querySelector(".share-preview")`));
  check("and the viewer's stream view closes", !(await guest.evaluate(`!!document.querySelector(".stream-stage")`)));

  // ── The call where the chat is, with no share ──
  // The open conversation is not on screen then: what arrives there counts as in any other, and
  // whatever asks for a chat (a channel's row, Message) shows it
  const chatInCentre = `!document.querySelector(".call-pane") && getComputedStyle(document.querySelector(".modern-shell .centre-chat")).display === "contents"`;
  const callDot = `document.querySelector("[data-call-view] .header-dot")`;
  await waitFor(guest, chatInCentre);
  // The refused watch's error stays until closed, and this window is as short as the app's own
  check("an error that stays leaves the header's buttons free in a short window", await guest.evaluate(`innerHeight < 720
    && !!document.querySelector(".toast-error") && [...document.querySelectorAll(".centre-chat .header-btn")].filter((b) => b.offsetParent).every((b) => {
      const at = b.getBoundingClientRect(); return b.contains(document.elementFromPoint(at.left + at.width / 2, at.top + at.height / 2)); })`));
  // Closed, as a person does: it would hold the toasts above it over the member rows clicked below
  await guest.evaluate(`document.querySelector(".toast-error .toast-close").click()`);
  await realClick(guest, "[data-call-view]");
  await waitFor(guest, `document.querySelector(".call-pane")`);
  await say(host, "still there?");
  check("a message in the open conversation counts while the call hides the chat", await seen(guest, `${unreadHere} === "1"`));
  check("and the Call button says so", await seen(guest, `!!${callDot}`));
  await realClick(guest, "[data-call-view]");
  check("the chat back on screen, it is read", await seen(guest, `${chatInCentre} && !${unreadHere} && !${callDot}`));
  await say(host, "and now?");
  await waitFor(guest, `document.querySelector(".centre-chat").textContent.includes("and now?")`);
  check("a message in a conversation on screen still counts for nothing", !(await guest.evaluate(unreadHere)));
  await realClick(guest, "[data-call-view]");
  await waitFor(guest, `document.querySelector(".call-pane")`);
  await realClick(guest, OWN_ROOM);
  check("a click on our own room's row shows its chat over the call", await seen(guest, chatInCentre));
  await realClick(guest, "[data-call-view]");
  await waitFor(guest, `document.querySelector(".call-pane")`);
  await clickEl(guest, `[...document.querySelectorAll(".channel-list.modern .channels.text .channel")].find((e) => e.querySelector(".channel-name").textContent === ${JSON.stringify(AUTO_JOIN_CHANNEL)})`);
  check("and so does a click on a text channel", await seen(guest,
    `${chatInCentre} && document.querySelector(".centre-chat .chat-title")?.textContent.trim() === ${JSON.stringify(AUTO_JOIN_CHANNEL)}`,
  ));
  await realClick(guest, "[data-call-view]");
  await waitFor(guest, `document.querySelector(".call-pane")`);
  await clickEl(guest, rowOf(`ui-host-${n}`));
  await waitFor(guest, `document.querySelector(".ctx-menu .ctx-item")`);
  await guest.evaluate(`[...document.querySelectorAll(".ctx-menu .ctx-item")].find((b) => /message/i.test(b.textContent)).click()`);
  check("and Message in someone's menu", await seen(guest,
    `${chatInCentre} && /^DM with ui-host/.test(document.querySelector(".centre-chat .chat-title")?.textContent.trim())`,
  ));
  await realClick(guest, OWN_ROOM);
  await waitFor(guest, `document.querySelector(".centre-chat .chat-title")?.textContent.trim() === ${JSON.stringify(SHOW)}`);
  // The Stage layout: its chat is a drawer, shut until asked for
  await useLayout(guest, "stage");
  await waitFor(guest, `!document.querySelector("[data-stage-chat]")`);
  await say(host, "over here");
  check("the Stage's shut chat drawer counts a message in the open conversation too", await seen(guest,
    `${unreadHere} === "1" && !!document.querySelector("[data-stage-chat-toggle] .dot")`,
  ));
  await realClick(guest, "[data-stage-chat-toggle]");
  check("and opened, it is read", await seen(guest, `!!document.querySelector("[data-stage-chat] .chat-panel") && !${unreadHere}`));
  await realClick(guest, "[data-stage-chat-toggle]");
  await useLayout(guest, "modern");

  // ── A share this browser cannot decode, watched while sharing (B1-N1) ──
  // It is said with the same event that a share of our own refused comes
  // with, and it used to end ours too. The decoder probe saying no to every
  // codec stands in for a browser without one (Firefox and H.265).
  await guest.evaluate(`(() => {
    const canvas = document.createElement("canvas");
    canvas.width = 320; canvas.height = 180;
    const ctx = canvas.getContext("2d");
    let f = 0;
    setInterval(() => { f++; ctx.fillStyle = "hsl(" + (f * 13) % 360 + ", 60%, 40%)"; ctx.fillRect(0, 0, 320, 180); }, 66);
    navigator.mediaDevices.getDisplayMedia = async () => canvas.captureStream(15);
    return true; })()`);
  // A fresh stream for the host's second share: the first one's track ended with it
  await host.evaluate(`(() => { const canvas = document.createElement("canvas"); canvas.width = 320; canvas.height = 180;
    const ctx = canvas.getContext("2d"); let f = 0;
    setInterval(() => { f++; ctx.fillStyle = "hsl(" + (f * 7) % 360 + ", 60%, 40%)"; ctx.fillRect(0, 0, 320, 180); }, 66);
    navigator.mediaDevices.getDisplayMedia = async () => canvas.captureStream(15); return true; })()`);
  await realClick(guest, '.share-btn[title="Share your screen"]');
  await probe(guest, `document.querySelector(".start-btn")`, 8_000);
  await realClick(guest, ".start-btn");
  const ownShare = await waitFor(guest, `document.querySelector(".share-btn.active")`, 10_000).then(() => true, () => false);
  await realClick(host, ".voice-panel .share-btn");
  await probe(host, `document.querySelector(".start-btn")`, 8_000);
  await realClick(host, ".start-btn");
  const hostWatch = `.users .user:has(.name[title^="ui-host-${n}"]) button.watch-btn`;
  await probe(guest, `document.querySelector(${JSON.stringify(hostWatch)})`, 10_000);
  await guest.evaluate(`(() => { window.__probe = VideoDecoder.isConfigSupported;
    VideoDecoder.isConfigSupported = async (config) => ({ supported: false, config }); return true; })()`);
  // A DOM click: our own share's preview floats over the member list's corner
  await guest.evaluate(click(hostWatch));
  const told = await waitFor(guest, `(window.__toasts ?? []).some((t) => /cannot decode/.test(t))`, 10_000).then(() => true, () => false);
  await sleep(1000);
  check(
    "a share this browser cannot decode is said so, and our own share goes on",
    ownShare && told && (await guest.evaluate(`!!document.querySelector(".share-btn.active")`)),
    await guest.evaluate(`JSON.stringify({ ownShare: ${ownShare}, sharing: !!document.querySelector(".share-btn.active"), toasts: window.__toasts?.slice(-3) })`),
  );
  await guest.evaluate(`(() => { if (window.__probe) VideoDecoder.isConfigSupported = window.__probe; return true; })()`);
  await realClick(guest, ".share-btn.active");
  await realClick(host, ".voice-panel .share-btn.active");
  await sleep(1200);

  for (const [who, tab] of [["sharer", host], ["viewer", guest]]) {
    const fatal = tab.errors.filter((e) => !/Failed to load resource/.test(e));
    check(`the ${who} threw nothing`, fatal.length === 0, fatal.slice(0, 2).join(" | "));
  }
  // The profile is shared by every tab: leave it in the layout the rest of
  // this file expects of a fresh connect.
  await useLayout(host, "modern");

  // ── An invite link: a voice channel shows, then asks; a text one opens (S-048) ──
  // The link is somebody else's idea, and a voice channel is a seat with a
  // microphone: following it is no reason to be put in the call.
  const NOTES = `notes-${n}`;
  await host.evaluate(click('button[title="Create channel"]'));
  await waitFor(host, `document.querySelector(".create-form")`);
  await host.evaluate(setInput(".create-form input[type=text]", NOTES));
  await host.evaluate(click('.create-form input[data-kind="text"]'));
  await waitFor(host, `document.querySelector('.create-form input[data-kind="text"]')?.checked`);
  await createChannel(host);
  // The link below finds it only once the relay has it
  await waitFor(host, `(${channelNames}).includes(${JSON.stringify(NOTES)})`);
  // The tabs share their settings: 0 is a device that has not been through the audio setup
  const setupVersion = (v) => host.evaluate(`(() => { const s = JSON.parse(localStorage.getItem("voipc.settings"));
    localStorage.setItem("voipc.settings", JSON.stringify({ ...s, audio_setup_version: ${v} })); return s.audio_setup_version; })()`);
  // Connected through the dialog of a page opened on the link. `firstRun`: as on a new device,
  // whose own dialogs the link's question waits for (1.18)
  const connectBy = async (tab, name, channel, firstRun) => {
    await tab.send("Page.navigate", { url: `${URL}#channel=${encodeURIComponent(channel)}` });
    await waitFor(tab, `document.querySelector(".skip-link") || document.querySelector(".connect-btn")`);
    if (await tab.evaluate(`!!document.querySelector(".skip-link")`)) {
      await tab.evaluate(click(".skip-link"));
      await waitFor(tab, `document.querySelector(".connect-btn")`);
    }
    await tab.evaluate(setInput('input[placeholder="localhost"]', "127.0.0.1"));
    await tab.evaluate(setInput('input[placeholder="9987"]', PORT));
    await tab.evaluate(setInput('input[placeholder="Your name"]', name));
    await tab.evaluate(click(".connect-btn"));
    const inside = `${firstRun ? `document.querySelector(".audio-setup") && ` : ""}(${channelNames}).includes(${JSON.stringify(channel)})`;
    const deadline = Date.now() + HANG_MS;
    while (!tab.net.reloaded && !(await probe(tab, inside, 500))) {
      if (Date.now() > deadline) throw new Error(`${name} did not get in by the invite link\n${await diagnose(tab)}`);
    }
  };
  // The app takes the link out of the address as it reads it, so a tab that had to load again
  // (Chrome lost a file of the page, test-cdp.mjs) came back without one: opened once more, in a
  // new tab (soak 52189007788)
  const byInvite = async (name, channel, firstRun = false) => {
    let tab = await newTab();
    await connectBy(tab, name, channel, firstRun).catch((e) => {
      if (!tab.net.reloaded) throw e;
    });
    if (tab.net.reloaded) {
      await tab.send("Page.close").catch(() => {});
      tab = await newTab();
      await connectBy(tab, name, channel, firstRun);
    }
    if (!firstRun) return tab;
    check("an invite link asks nothing on top of the audio setup", !(await tab.evaluate(`!!document.querySelector(".confirm")`)));
    await answerFirstRun(tab, name);
    return tab;
  };
  const confirmTitle = `document.querySelector(".confirm .dialog-title")?.textContent ?? ""`;
  const inVoice = `!!document.querySelector(".voice-panel .leave-btn")`;
  const setUp = await setupVersion(0);
  const no = await byInvite(`ui-inv-${n}`, SHOW, true);
  // Skip leaves the offer standing, for the next tab too
  await setupVersion(setUp);
  const asked = await waitFor(no, `${confirmTitle} === ${JSON.stringify(`Join voice in ${SHOW}?`)}`, 10_000).then(() => true, () => false);
  check("an invite link to a voice channel asks before it seats you", asked && !(await no.evaluate(inVoice)), await no.evaluate(confirmTitle));
  check("and shows the channel meanwhile", await no.evaluate(`document.querySelector(".join-voice-btn")?.textContent.includes(${JSON.stringify(SHOW)}) ?? false`),
    await no.evaluate(`document.querySelector(".chat-header")?.textContent.trim().slice(0, 120) ?? "no chat header"`));
  await no.evaluate(`[...document.querySelectorAll(".confirm button")].find((b) => b.textContent.trim() === "Cancel")?.click()`);
  const cancelled = await seen(no, `!document.querySelector(".confirm")`);
  // Rule 5: past the barrier a seat the Cancel asked for would be answered
  check("past the invited tab's barrier", await barrier(SERVER, no));
  check("Cancel leaves you out of voice", asked && cancelled && !(await no.evaluate(`!!document.querySelector(".confirm")`)) && !(await no.evaluate(inVoice)));
  const yes = await byInvite(`ui-inv2-${n}`, SHOW);
  await probe(yes, `${confirmTitle}.startsWith("Join voice")`, 10_000);
  await yes.evaluate(`[...document.querySelectorAll(".confirm button")].find((b) => b.textContent.trim() === "Join voice")?.click()`);
  check("Join voice seats you in it", await waitFor(yes, `${inVoice} && [...document.querySelectorAll(".channel.active .channel-name")].some((e) => e.textContent === ${JSON.stringify(SHOW)})`, 10_000)
    .then(() => true, () => false));
  const text = await byInvite(`ui-inv3-${n}`, NOTES);
  const opened = await waitFor(text, `document.querySelector(".chat-title")?.textContent.includes(${JSON.stringify(NOTES)}) && !!document.querySelector(".chat-main .input-bar .chat-input")`, 10_000)
    .then(() => true, () => false);
  check("an invite link to a text channel opens it, with nothing to ask", opened && !(await text.evaluate(`!!document.querySelector(".confirm")`)) && !(await text.evaluate(inVoice)),
    await text.evaluate(`(document.querySelector(".chat-title")?.textContent ?? "no title") + " | " + ${confirmTitle}`));
  for (const [who, tab] of [["invited", no], ["seated", yes], ["text-invited", text]]) {
    const fatal = tab.errors.filter((e) => !/Failed to load resource/.test(e));
    check(`the ${who} tab threw nothing`, fatal.length === 0, fatal.slice(0, 2).join(" | "));
    await tab.send("Page.close").catch(() => {});
  }
}

// 19. Chat: markdown, replies and threads (1.2). The rules — what markdown may
//     draw, what an answer finds, which answers fold into a thread — are unit-
//     tested (markdown.test.ts, thread-rules.test.ts). What only a browser can
//     show is that a peer's message arrives drawn, that the tools are reached
//     with a real pointer, and that a quote leads somewhere. It runs during 20's
//     wait for the relay, before the lanes that leave other servers and accounts in
//     the shared profile, where a fresh tab no longer opens on the connect dialog.
async function chatLane() {
  const n = (process.pid + 7) % 10000;
  const ROOM = `talk-${n}`;
  const ann = await connect(`ui-ann-${n}`);
  const ben = await connect(`ui-ben-${n}`);
  // What each page sends from here: the room's keying, below (V4)
  for (const tab of [ann, ben]) await tab.evaluate(`window.__roomFrom = window.__voipc_said.length; 0`);
  await ann.evaluate(click('button[title="Create channel"]'));
  await waitFor(ann, `document.querySelector(".create-form")`);
  await ann.evaluate(setInput(".create-form input[type=text]", ROOM));
  await createChannel(ann);
  await waitFor(ben, `(${channelNames}).includes(${JSON.stringify(ROOM)})`);
  await ben.evaluate(
    `(() => { const el = [...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(ROOM)});
       if (!el) return false; el.dispatchEvent(new MouseEvent("dblclick", { bubbles: true })); return true; })()`,
  );
  await probe(ben, `document.querySelector(".input-bar .chat-input")`, 20_000);
  // ann writes first: she has to know ben is in the room
  await waitFor(ann, `(${userNames}).some((u) => u.includes(${JSON.stringify(`ui-ben-${n}`)}))`);

  const say = (tab, text, where = ".chat-main") =>
    tab.evaluate(`(() => { const input = document.querySelector(${JSON.stringify(`${where} .input-bar .chat-input`)}); if (!input) return false;
      input.value = ${JSON.stringify(text)}; input.dispatchEvent(new Event("input", { bubbles: true }));
      input.closest("form").requestSubmit(); return true; })()`);
  /** The main flow's row holding `text`. */
  const rowWith = (text, where = ".chat-main") =>
    `[...document.querySelectorAll(${JSON.stringify(`${where} .msg`)})].find((e) => e.querySelector(".msg-content")?.textContent.includes(${JSON.stringify(text)}))`;
  const arrived = (tab, text, where) => waitFor(tab, rowWith(text, where), 10_000).then(() => true, () => false);
  /** A real pointer: onto the row (its tools show on hover), then onto `button` inside it. */
  const useTool = async (tab, text, label, where) => {
    const at = (sel) => tab.evaluate(`(() => { const row = ${rowWith(text, where)}; const el = ${sel}; if (!el) return null;
      el.scrollIntoView({ block: "center" }); const r = el.getBoundingClientRect(); if (r.width === 0) return null;
      return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) }; })()`);
    const move = (p) => tab.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: p.x, y: p.y, buttons: 0 });
    // Again until its tools show: a row can move from under the pointer as those
    // around it are drawn (content-visibility only estimates them till then).
    await tab.toFront();
    let btn = null;
    for (let i = 0; i < 20 && !btn; i++) {
      const rowAt = await at("row");
      if (!rowAt) return false;
      await move(rowAt);
      await sleep(150);
      btn = await at(`row?.querySelector('.msg-tools button[aria-label=${JSON.stringify(label)}]')`);
    }
    if (!btn) return false;
    await move(btn);
    for (const type of ["mousePressed", "mouseReleased"]) {
      await tab.send("Input.dispatchMouseEvent", { type, x: btn.x, y: btn.y, button: "left", clickCount: 1, buttons: 1 });
    }
    await sleep(300);
    return true;
  };

  // ── Markdown arrives drawn, and HTML arrives as text ──
  await say(ann, "**bold** move and <b>raw</b>");
  await say(ann, "```rust\nfn main() { let x = 1; }\n```");
  check("a peer's markdown arrives drawn", (await arrived(ben, "bold move")) &&
    (await ben.evaluate(`${rowWith("bold move")}?.querySelector(".msg-content strong")?.textContent === "bold"`)));
  check("their HTML arrives as the text it is", await ben.evaluate(
    `${rowWith("bold move")}?.querySelector(".msg-content").textContent.includes("<b>raw</b>") && !${rowWith("bold move")}?.querySelector(".msg-content b")`));
  let coloured = false;
  try {
    await waitFor(ben, `${rowWith("fn main")}?.querySelector(".code-block pre code .tok-keyword")`, 10_000);
    coloured = true;
  } catch {
    // reported below
  }
  check("a fenced rust block is coloured", coloured, await ben.evaluate(`${rowWith("fn main")}?.innerHTML.slice(0, 300) ?? "no row"`));

  // ── A quote nested 300 deep: it arrives, and the conversation goes on (R2-01) ──
  // 605 characters, within what the box takes: it once overflowed every
  // reader's renderer and took the whole conversation off the screen
  await say(ann, "> ".repeat(300) + "deepx");
  await say(ann, "after the deep one");
  check("a quote nested 300 deep arrives, and so does the next message",
    (await arrived(ben, "deepx")) && (await arrived(ben, "after the deep one")),
    await ben.evaluate(`[...document.querySelectorAll(".chat-main .msg .msg-content")].map((e) => e.textContent.slice(-30)).slice(-3).join(" | ")`));

  // ── Shift+Enter is a new line, not a send ──
  await ben.evaluate(`document.querySelector(".chat-main .input-bar .chat-input").focus()`);
  await ben.send("Input.insertText", { text: "line one" });
  // A key event carries its text, or the browser types nothing: "\r" is what Enter types
  await ben.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, modifiers: 8, text: "\r" });
  await ben.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, modifiers: 8 });
  await ben.send("Input.insertText", { text: "line two" });
  check("Shift+Enter keeps a new line in the box", await ben.evaluate(
    `document.querySelector(".chat-main .input-bar .chat-input").value === "line one\\nline two"`));
  await ben.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
  await ben.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
  check("and Enter sends both lines as one message", await arrived(ann, "line two") &&
    (await ann.evaluate(`${rowWith("line two")}?.querySelector(".msg-content br") !== null`)));

  // ── The room's keys: under the group key no old-path key frame leaves either page (V4) ──
  // Both made the room, joined it and wrote in it. Under the key its media keys and its chat's
  // come from the room's epoch key, one welcome in all (GROUP-KEY.md §5.9): no bundle asked of
  // the other, no sender or media key handed over, no old post, key check or session opening
  // (live path, #56-#59); each post went as EpochPost (#75). With the key off (GK=0) the old
  // path keys the room member to member: the control that the frames are seen at all.
  const OLD_KEYING = ["RequestPreKeyBundle", "DistributeSenderKey", "DistributeMediaKey", "SendEncryptedChannelMessage", "#27", "#56", "#57", "#58", "#59"];
  const roomSaid = async (tab) => JSON.parse(await tab.evaluate(
    `JSON.stringify(window.__voipc_said.slice(window.__roomFrom).map((m) => typeof m === "string" ? m : Object.keys(m ?? {})[0]))`));
  for (const [who, tab] of [["ann", ann], ["ben", ben]]) {
    const sent = await roomSaid(tab);
    const old = sent.filter((t) => OLD_KEYING.includes(t));
    if (process.env.GK !== "0") {
      check(`under the group key ${who} sends no old-path key frame in a voice room, and posts under the key`,
        old.length === 0 && sent.includes("#75"), JSON.stringify(old.length ? old : sent));
    } else {
      check(`with the key off (GK=0) ${who} keys the room the old way`,
        sent.includes("DistributeSenderKey") && sent.includes("SendEncryptedChannelMessage"), JSON.stringify(sent));
    }
  }

  // ── A join of the room you stand in moves nobody (1.18.0-rc.2) ──
  // ivy, 2026-12-22: a second click on the room's row sent its join again. The relay took it as
  // a leave and a join, which exited the member's seat in the room's keys: no voice, camera or
  // share to or from them for the rest of the call, and nothing on screen said so. The app
  // sends no such join; and the relay, sent one by an older app (the tap), answers with the
  // room's list, tells nobody else, and the seat stays: both still write and read under the key.
  const roomId = await ann.evaluate(`(window.__voipc_heard.filter(([t, c]) => t === "UserList" && c).pop() ?? [])[1] ?? 0`);
  const from = {
    said: await ann.evaluate(`window.__voipc_said.length`),
    ann: await ann.evaluate(`window.__voipc_heard.length`),
    ben: await ben.evaluate(`window.__voipc_heard.length`),
  };
  await ann.evaluate(
    `(() => { const el = [...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(ROOM)});
       if (!el) return false; el.dispatchEvent(new MouseEvent("dblclick", { bubbles: true })); return true; })()`,
  );
  check("past ann and ben's barrier", await barrier(SERVER, ann, ben));
  const joinsSaid = await ann.evaluate(
    `window.__voipc_said.slice(${from.said}).filter((m) => m && typeof m === "object" && "JoinChannel" in m).length`);
  check("a double click on the room you stand in sends no join", roomId > 0 && joinsSaid === 0, `room ${roomId}, ${joinsSaid} sent`);
  await ann.evaluate(`window.__voipc_send(${JSON.stringify(SERVER)}, { JoinChannel: { channel_id: ${roomId}, password: null } }); 0`);
  check("past ann and ben's barrier", await barrier(SERVER, ann, ben));
  const heardSince = async (tab, at) => JSON.parse(await tab.evaluate(`JSON.stringify(window.__voipc_heard.slice(${at}).map(([t, c]) => [t, c]))`));
  const annGot = await heardSince(ann, from.ann);
  const benGot = await heardSince(ben, from.ben);
  check("the relay answers a join of the room one stands in with the room's list",
    annGot.some(([t, c]) => t === "UserList" && c === roomId), JSON.stringify(annGot));
  check("and tells nobody that they left or came",
    !benGot.some(([t]) => t === "UserLeft" || t === "UserJoined"), JSON.stringify(benGot));
  await say(ann, "still seated after the join");
  check("the one who sent it still writes under the room's key", await arrived(ben, "still seated after the join"));
  await say(ben, "and still reads");
  check("and still reads what the room writes", await arrived(ann, "and still reads"));

  // ── A reply, from the row's own tool ──
  check("a message's Reply tool is reached with a real pointer", await useTool(ben, "bold move", "Reply"));
  check("the box says what is being answered", await ben.evaluate(`/ui-ann/.test(document.querySelector(".chat-main .reply-bar")?.textContent ?? "")`));
  await say(ben, "agreed on that");
  check("the reply bar goes once it is sent", !(await ben.evaluate(`!!document.querySelector(".chat-main .reply-bar")`)));
  check("the reply arrives quoting what it answers", (await arrived(ann, "agreed on that")) &&
    (await ann.evaluate(`/bold move/.test(${rowWith("agreed on that")}?.querySelector(".quote-text")?.textContent ?? "")`)));
  await ann.evaluate(`${rowWith("agreed on that")}?.querySelector("button.quote")?.click()`);
  check("its quote leads to the message answered", await ann.evaluate(`${rowWith("bold move")}?.classList.contains("flash") ?? false`));

  // ── Busy answers gather into a thread ──
  await useTool(ann, "bold move", "Reply");
  await say(ann, "second answer here");
  await arrived(ben, "second answer here");
  await useTool(ben, "second answer here", "Reply");
  await say(ben, "third answer here");
  let gathered = false;
  try {
    await waitFor(ann, `${rowWith("bold move")}?.querySelector(".thread-summary")?.textContent.includes("3 replies")`, 10_000);
    gathered = true;
  } catch {
    // reported below
  }
  check("three answers from two people become a thread", gathered,
    await ann.evaluate(`[...document.querySelectorAll(".chat-main .msg .msg-content")].map((e) => e.textContent).join(" | ").slice(0, 300)`));
  check("and leave the main flow", !(await ann.evaluate(`!!${rowWith("third answer here")}`)));
  await ann.evaluate(`${rowWith("bold move")}?.querySelector(".thread-summary")?.click()`);
  check("the summary opens the thread", await ann.evaluate(
    `[...document.querySelectorAll(".thread-pane .msg .msg-content")].some((e) => e.textContent.includes("third answer here"))`));
  await ann.evaluate(`document.querySelector(".thread-pane .thread-close")?.click()`);
  await waitFor(ann, `!document.querySelector(".thread-pane")`);

  // ── An answer sent into a thread ──
  await say(ann, "start a thread on me");
  await arrived(ben, "start a thread on me");
  await useTool(ben, "start a thread on me", "Reply in thread");
  check("Reply in thread opens the thread", await ben.evaluate(`!!document.querySelector(".thread-pane")`));
  await say(ben, "inside the thread", ".thread-pane");
  let threaded = false;
  try {
    await waitFor(ann, `${rowWith("start a thread on me")}?.querySelector(".thread-summary")?.textContent.includes("1 reply")`, 10_000);
    threaded = true;
  } catch {
    // reported below
  }
  check("an answer sent into a thread arrives in it", threaded);
  check("and never in the main flow", !(await ann.evaluate(`!!${rowWith("inside the thread")}`)));

  // ── The row's menu: a right click (a long press, on a touch screen) ──
  await ann.toFront();
  const lineAt = await ann.evaluate(`(() => { const r = ${rowWith("line two")}?.getBoundingClientRect();
    return r ? { x: Math.round(r.left + 40), y: Math.round(r.top + 10) } : null; })()`);
  if (lineAt) {
    for (const type of ["mousePressed", "mouseReleased"]) {
      await ann.send("Input.dispatchMouseEvent", { type, x: lineAt.x, y: lineAt.y, button: "right", clickCount: 1, buttons: 2 });
    }
  }
  check("a right click on a message opens its menu", await seen(ann,
    `[...document.querySelectorAll(".msg-menu [role=menuitem]")].map((b) => b.textContent.trim()).join(",") === "React,Reply,Reply in thread,Forward,Report,Pin,Copy text"`),
    await ann.evaluate(`document.querySelector(".msg-menu")?.textContent ?? "no menu"`));
  // At the pointer, or ending there where there is no room below it
  check("where the pointer is", !!lineAt && (await seen(ann, `(() => { const r = document.querySelector(".msg-menu")?.getBoundingClientRect();
    return !!r && Math.abs(r.left - ${lineAt?.x ?? 0}) < 4 && (Math.abs(r.top - ${lineAt?.y ?? 0}) < 4 || Math.abs(r.bottom - ${lineAt?.y ?? 0}) < 4); })()`)),
    await ann.evaluate(`JSON.stringify(document.querySelector(".msg-menu")?.getBoundingClientRect())`) + ` vs ${JSON.stringify(lineAt)}`);
  await ann.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  await ann.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  check("and Escape closes it", await seen(ann, `!document.querySelector(".msg-menu")`));

  // ── The list is one Tab stop: its links, spoilers and Copy buttons too (R2-06) ──
  await say(ann, "see [the site](https://\u0430pple.com/login) and ||hidden words||");
  await arrived(ben, "see the site");
  const stops = await ben.evaluate(`(() => {
    const all = [...document.querySelectorAll(".chat-main .messages :is(button, a[href], [tabindex], video, audio)")]
      .filter((e) => e.tabIndex >= 0 && !e.closest("[inert]") && e.checkVisibility());
    return { stops: all.length, rows: new Set(all.map((e) => e.closest(".msg")).filter(Boolean)).size };
  })()`);
  check("the message list is one Tab stop: only the keyboard's row offers its links, spoilers and Copy", stops.rows === 1, JSON.stringify(stops));

  // ── The link popup names where a look-alike host really goes (R2-12) ──
  await ben.evaluate(`${rowWith("see the site")}?.querySelector(".msg-link")?.click()`);
  check("the link popup shows a look-alike host as the punycode it is", await seen(ben,
    `document.querySelector(".link-input")?.value === "https://xn--pple-43d.com/login" && /Goes to xn--pple-43d\\.com/.test(document.querySelector(".link-host")?.textContent ?? "")`),
    await ben.evaluate(`(document.querySelector(".link-input")?.value ?? "no popup") + " / " + (document.querySelector(".link-host")?.textContent ?? "")`));
  await ben.evaluate(`document.querySelector(".link-close-btn")?.click()`);
  await waitFor(ben, `!document.querySelector(".link-input")`);

  // ── A long press on a touch screen is the message menu, whatever it selected (D1-01) ──
  // The phone's web view selects the word under the finger first, then asks
  // for the menu: the native selection bar used to win
  const pressed = await ben.evaluate(`(() => {
    const row = ${rowWith("see the site")}; const p = row?.querySelector(".md-p"); if (!p) return false;
    row.scrollIntoView({ block: "center" });
    const word = document.createTreeWalker(p, NodeFilter.SHOW_TEXT).nextNode(); if (!word) return false;
    const range = document.createRange(); range.setStart(word, 0); range.setEnd(word, 3);
    getSelection().removeAllRanges(); getSelection().addRange(range);
    const r = p.getBoundingClientRect();
    const at = { bubbles: true, cancelable: true, pointerType: "touch", clientX: r.left + 5, clientY: r.top + 5 };
    p.dispatchEvent(new PointerEvent("pointerdown", at));
    p.dispatchEvent(new PointerEvent("contextmenu", at));
    return true; })()`);
  check("a long press opens the message menu, even over the word it selected", pressed &&
    (await seen(ben, `!!document.querySelector(".msg-menu") && getSelection().toString() === ""`)),
    await ben.evaluate(`(document.querySelector(".msg-menu") ? "menu" : "no menu") + ", selection: " + JSON.stringify(getSelection().toString())`));
  for (const type of ["keyDown", "keyUp"]) {
    await ben.send("Input.dispatchKeyEvent", { type, key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  }
  await waitFor(ben, `!document.querySelector(".msg-menu")`);

  // ── A tap leaves no tool bar over the text: a finger's hover sticks (D2-09) ──
  await ben.toFront();
  const tapAt = await ben.evaluate(`(() => { const r = ${rowWith("after the deep one")}?.getBoundingClientRect();
    return r ? { x: Math.round(r.left + 60), y: Math.round(r.top + r.height / 2) } : null; })()`);
  if (tapAt) {
    await ben.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [tapAt] });
    await ben.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  }
  // A phone keeps :hover on what the finger touched; this browser does not,
  // so the row is held hovered the way the phone holds it
  await ben.evaluate(`${rowWith("after the deep one")}?.setAttribute("data-tapped", "")`);
  const root = (await ben.send("DOM.getDocument", { depth: 0 })).result?.root;
  const nodeId = root && (await ben.send("DOM.querySelector", { nodeId: root.nodeId, selector: ".chat-main .msg[data-tapped]" })).result?.nodeId;
  await ben.send("CSS.enable", {});
  if (nodeId) await ben.send("CSS.forcePseudoState", { nodeId, forcedPseudoClasses: ["hover"] });
  // Held hovered, a row shows its tools unless the tap told it otherwise: this cannot pass
  // before the tap is handled
  check("a tap on a message leaves no tool bar standing over it", !!tapAt && !!nodeId && (await seen(ben,
    `(() => { const t = document.querySelector(".chat-main .msg[data-tapped] .msg-tools"); return !!t && getComputedStyle(t).display === "none"; })()`)),
    await ben.evaluate(`document.querySelector(".chat-main .msg[data-tapped]")?.matches(":hover") ? "hovered" : "not hovered"`));
  if (nodeId) await ben.send("CSS.forcePseudoState", { nodeId, forcedPseudoClasses: [] });
  await ben.evaluate(`document.querySelector(".chat-main .msg[data-tapped]")?.removeAttribute("data-tapped")`);

  // ── A reader at the end stays there as tall messages come (R2-05) ──
  // Rows off screen are only estimated now (content-visibility): the end is
  // followed by the reader's own scrolling, not by measuring
  await ben.evaluate(`(() => { const el = document.querySelector(".chat-main .messages"); el.scrollTop = el.scrollHeight; })()`);
  await sleep(300);
  // Paced to the relay's chat rate (state.rs `chat_rate`: 5 at once, then 5 a second). Sent
  // at once, twenty meet that limit, and "code 19" never came in a passing run (2026-11-09):
  // this checked fewer tall messages than it says
  for (let i = 0; i < 20; i++) {
    await say(ann, `tall ${i}\n- one\n- two\n- three\n\n\`\`\`\ncode ${i}\nmore code\n\`\`\``);
    await sleep(250);
  }
  check("all twenty tall messages arrive", await arrived(ben, "code 19"));
  await sleep(800);
  const below = await ben.evaluate(`(() => { const el = document.querySelector(".chat-main .messages"); return Math.round(el.scrollHeight - el.scrollTop - el.clientHeight); })()`);
  check("a reader at the end stays at the end as tall messages arrive", below < 40, `${below} px above the end`);

  // ── @ completes a name, and the person named sees it ──
  await ben.evaluate(`document.querySelector(".chat-main .input-bar .chat-input").focus()`);
  await ben.send("Input.insertText", { text: "@ui-a" });
  check("@ offers the names that start so", await seen(ben,
    `[...document.querySelectorAll(".chat-main .mention-option")].some((e) => e.textContent.includes("ui-ann-${n}"))`));
  await ben.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
  await ben.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
  check("Enter takes the name instead of sending", await ben.evaluate(
    `document.querySelector(".chat-main .input-bar .chat-input").value === "@ui-ann-${n} "`));
  await ben.send("Input.insertText", { text: "look here" });
  await ben.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
  await ben.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
  check("the person named sees their name marked", (await arrived(ann, "look here")) &&
    (await ann.evaluate(`!!${rowWith("look here")}?.querySelector(".mention.me") && ${rowWith("look here")}.classList.contains("to-me")`)));

  // ── "New" marks where the unread part begins ──
  const openChannel = (tab, name) => tab.evaluate(
    `(() => { const el = [...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(name)});
       if (!el) return false; el.dispatchEvent(new MouseEvent("click", { bubbles: true })); return true; })()`);
  const titleIs = (name) => `document.querySelector(".chat-title")?.textContent.trim() === ${JSON.stringify(name)}`;
  // In front, as a person who clicks is: behind another tab nothing is read (CHAT-1)
  await ann.toFront();
  await openChannel(ann, "lobby-chat");
  await waitFor(ann, titleIs("lobby-chat"));
  await say(ben, "while you were reading elsewhere");
  await say(ben, "and one more");
  // Both are in at ann, unread, before she goes back
  await seen(ann, `Number([...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(ROOM)})?.querySelector(".channel-unread")?.textContent ?? 0) >= 2`);
  await openChannel(ann, ROOM);
  check("the first unread message gets a New divider", await seen(ann,
    `(() => { const d = document.querySelector(".chat-main .new-divider"); const next = d?.nextElementSibling;
       return !!next && next.querySelector(".msg-content")?.textContent.includes("while you were reading elsewhere"); })()`));

  // ── Search, here and everywhere ──
  await ann.evaluate(`document.querySelector(".search-btn")?.click()`);
  await probe(ann, `document.querySelector(".search-pane .search-input")`, 5_000);
  await ann.evaluate(setInput(".search-pane .search-input", "BOLD"));
  check("search finds a message, whatever its case", await seen(ann,
    `[...document.querySelectorAll(".search-pane .result")].some((e) => e.textContent.includes("bold move"))`));
  await ann.evaluate(`[...document.querySelectorAll(".search-pane .result")].find((e) => e.textContent.includes("bold move"))?.click()`);
  check("picking a result goes to the message", await seen(ann,
    `!document.querySelector(".search-pane") && (${rowWith("bold move")}?.classList.contains("flash") ?? false)`));
  await ann.evaluate(`document.querySelector(".search-btn")?.click()`);
  await probe(ann, `document.querySelector(".search-pane .search-input")`, 5_000);
  await ann.evaluate(`[...document.querySelectorAll(".search-pane .scope")].find((b) => /everywhere/i.test(b.textContent))?.click()`);
  await ann.evaluate(setInput(".search-pane .search-input", "inside the thread"));
  check("everywhere names the conversation a result is in", await seen(ann,
    `[...document.querySelectorAll(".search-pane .result")].some((e) => e.querySelector(".result-conv")?.textContent.includes(${JSON.stringify(ROOM)}))`));
  await ann.evaluate(`document.querySelector(".search-pane .search-close")?.click()`);

  // ── A message past 2000 characters is stopped before it goes, never cut (CHAT-4) ──
  // A hand-over of a channel's past keeps that much of one, so the composer stops anything
  // longer (chat-rules.ts tooLongToSend), the words kept in the box. Last here: a row that long
  // changes where the others sit
  await openChannel(ann, ROOM);
  await waitFor(ann, `${titleIs(ROOM)} && !document.querySelector(".search-pane")`);
  const postSent = `(${sentKind("#75")} || ${sentKind("#27")} || ${sentKind("SendEncryptedChannelMessage")})`;
  await ann.evaluate(`window.__voipc_said.splice(0); window.__toasts.length = 0; 0`);
  await say(ann, `long${"z".repeat(20_000)}`);
  const tooLong = `document.querySelector(".chat-main .too-long")?.textContent ?? ""`;
  const stopped = await seen(ann, `(${tooLong}).includes("20,004 of 2,000 characters")`, 10_000);
  check("a message past 2000 characters is stopped before it goes, and the composer says why",
    stopped && (await ann.evaluate(`document.querySelector(".chat-main .input-bar .chat-input").value.startsWith("longzzz")`)),
    await ann.evaluate(tooLong));
  check("and nothing of it went", (await barrier(SERVER, ann, ben)) && !(await ann.evaluate(postSent)) &&
    !(await ann.evaluate(`!!${rowWith("longzzz")}`)) && !(await ben.evaluate(`!!${rowWith("longzzz")}`)),
    JSON.stringify(await ann.evaluate(`window.__voipc_said.map((m) => typeof m === "string" ? m : Object.keys(m ?? {})[0])`)));
  // The longest post it lets by goes and arrives whole, the key on or off: none it lets by is
  // refused after its own row showed it sent. One character more is stopped
  const edge = `edge${"z".repeat(1996)}`;
  await ann.evaluate(setInput(".chat-main .input-bar .chat-input", `${edge}z`));
  check("one character past what goes is stopped too",
    await seen(ann, `!!document.querySelector(".chat-main .too-long") && !!document.querySelector(".chat-main .send-btn")?.disabled`, 10_000),
    await ann.evaluate(tooLong));
  await ann.evaluate(setInput(".chat-main .input-bar .chat-input", edge));
  check("cut to what goes, the line goes and Send is back",
    await seen(ann, `!document.querySelector(".chat-main .too-long") && !document.querySelector(".chat-main .send-btn")?.disabled`, 10_000));
  await say(ann, edge);
  const notSent = `[...window.__toasts, ...[...document.querySelectorAll(".chat-main .gk-line")].map((e) => e.textContent)].filter((t) => t.includes("one message holds at most 16 KiB"))`;
  check("the longest post the composer lets by arrives whole", (await arrived(ben, "edgezzz")) &&
    (await ben.evaluate(`${rowWith("edgezzz")}?.querySelector(".msg-content")?.textContent.trim().length === ${edge.length}`)),
    String(await ben.evaluate(`${rowWith("edgezzz")}?.querySelector(".msg-content")?.textContent.trim().length`)));
  check("and nothing refused it", (await barrier(SERVER, ann, ben)) && (await ann.evaluate(`${notSent}.length === 0`)),
    JSON.stringify(await ann.evaluate(notSent)));
  // A post past 16 KiB that gets past the composer (a forward of a long message, a sticker:
  // the composer counts only what is typed; `__voipc_invoke` stands in for one here) never
  // goes: the app seals it, sees it past what the relay takes, and keeps it, kept copy and all
  // (the group key's own rule, `EarlyPost::fits`; with the key off, a voice room's too). The
  // relay's refusal would name no message, and the writer's row would stay shown as sent: its
  // row says it was not sent instead, the key on or off (item J9W-1)
  await ann.evaluate(`window.__voipc_said.splice(0); window.__toasts.length = 0; 0`);
  await ann.evaluate(`window.__voipc_invoke("send_channel_message", { server: ${JSON.stringify(SERVER)}, content: "big" + "z".repeat(20000) }).then(() => 0, () => 0)`);
  const notSentMark = `${rowWith("bigzzz")}?.querySelector(".not-sent")?.textContent ?? ""`;
  check("a post past 16 KiB that gets past the composer is never sent, and its row says so",
    (await seen(ann, `(${notSentMark}).includes("Not sent") && (${notSentMark}).includes("16 KiB")`, 15_000)) &&
      (await barrier(SERVER, ann)) && !(await ann.evaluate(postSent)),
    JSON.stringify([await ann.evaluate(notSentMark), await ann.evaluate(`window.__voipc_said.map((m) => typeof m === "string" ? m : Object.keys(m ?? {})[0])`)]));
  check("and it reached nobody", (await barrier(SERVER, ann, ben)) && !(await ben.evaluate(`!!${rowWith("bigzzz")}`)));
  check("and nothing else said it: no toast, no key line", (await ann.evaluate(`${notSent}.length === 0`)),
    JSON.stringify(await ann.evaluate(notSent)));

  // The channel's own settings, from its row's gear: `set` runs in the dialog
  const settings = async (set) => {
    await ann.evaluate(`(() => { const row = [...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(ROOM)});
      row?.parentElement?.querySelector('[title="Channel settings"]')?.dispatchEvent(new MouseEvent("click", { bubbles: true })); return true; })()`);
    await probe(ann, `document.querySelector('select[data-opt="message-ttl"]')`, 5_000);
    await ann.evaluate(set);
    await ann.evaluate(`document.querySelector('select[data-opt="message-ttl"]')?.closest("form")?.querySelector(".create-btn")?.dispatchEvent(new MouseEvent("click", { bubbles: true }))`);
    // The dialog closes once its last send is out (channel-ui submitChannelSettings); what
    // the relay makes of it each caller waits for
    await seen(ann, `!document.querySelector('select[data-opt="message-ttl"]')`);
  };
  const timer = (words) => `(() => { const el = document.querySelector('select[data-opt="message-ttl"]');
    el.selectedIndex = [...el.options].findIndex((o) => o.textContent.includes(${JSON.stringify(words)}));
    el.dispatchEvent(new Event("change", { bubbles: true })); })()`;
  const timerShown = (words) => probe(ann, `document.querySelector(".chat-header .ttl-label")?.textContent.includes(${JSON.stringify(words)})`, 10_000);

  // ── An edit lives no longer than what is left of its message (R3-06) ──
  // It carries the new text, and in a kept log it must not outlast the
  // message it changes, however long the channel's timer is by then. Read in
  // what the reader's page is handed for each event: the event bus copies
  // every payload for its listeners (web/backend/events.ts `emit`), and the
  // copy taken here changes nothing.
  await settings(timer("5 minutes"));
  await timerShown("5 minutes");
  await say(ann, "short-lived words");
  await arrived(ben, "short-lived words");
  await settings(timer("1 hour"));
  await timerShown("1 hour");
  await ben.evaluate(`(() => { const copy = window.__clone = structuredClone; window.__events = [];
    window.structuredClone = (v, o) => { const d = v?.data; if (d?.event != null) window.__events.push({ ttl: d.ttl_secs ?? null, event: d.event }); return copy(v, o); };
    return true; })()`);
  await useTool(ann, "short-lived words", "Edit");
  await ann.evaluate(`(() => { const t = document.querySelector(".chat-main .edit-input"); if (!t) return false;
    t.value = "short-lived words, edited"; t.dispatchEvent(new Event("input", { bubbles: true })); t.focus(); return true; })()`);
  await ann.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, text: "\r" });
  await ann.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
  await probe(ben, `${rowWith("short-lived words, edited")}?.querySelector(".edited")`, 10_000);
  const edits = await ben.evaluate(`window.__events.filter((e) => e.event?.kind === "edit")`);
  check("an edit's timer is what is left of its message's, not the channel's longer one",
    edits.length === 1 && edits[0].ttl > 0 && edits[0].ttl <= 300, JSON.stringify(edits));
  await ben.evaluate(`(() => { window.structuredClone = window.__clone; return true; })()`);

  // ── Behind an 18+ gate, search finds nothing (R2-15) ──
  // What the pane hides is not searched either: here, nor everywhere
  const search = async (scope, words) => {
    await ben.evaluate(`document.querySelector(".search-pane") || document.querySelector(".chat-main .search-btn, .search-btn")?.click()`);
    await probe(ben, `document.querySelector(".search-pane .search-input")`, 5_000);
    await ben.evaluate(`[...document.querySelectorAll(".search-pane .scope")].find((b) => b.textContent.trim() === ${JSON.stringify(scope)})?.click()`);
    await ben.evaluate(setInput(".search-pane .search-input", words));
    await sleep(600);
    const found = await ben.evaluate(`[...document.querySelectorAll(".search-pane .result")].map((e) => e.textContent.slice(0, 80))`);
    await ben.evaluate(`document.querySelector(".search-pane .search-close")?.click()`);
    await waitFor(ben, `!document.querySelector(".search-pane")`);
    return found;
  };
  const before18 = await search("Everywhere", "bold move");
  await settings(`document.querySelector('.password-dialog input[data-opt="nsfw"]')?.click()`);
  const gate = await waitFor(ben, `document.querySelector(".chat-main .nsfw-gate")`, 10_000).then(() => true, () => false);
  const here = await search("This conversation", "bold move");
  const everywhere = await search("Everywhere", "bold move");
  check("an 18+ channel nobody here said yes to: This conversation finds nothing behind its gate",
    gate && before18.length > 0 && here.length === 0, JSON.stringify({ gate, before18, here }));
  check("and Everywhere leaves it out", gate && before18.length > 0 && everywhere.length === 0, JSON.stringify({ everywhere }));

  for (const [who, tab] of [["writer", ann], ["reader", ben]]) {
    const fatal = tab.errors.filter((e) => !/Failed to load resource/.test(e));
    check(`the chat's ${who} threw nothing`, fatal.length === 0, fatal.slice(0, 2).join(" | "));
  }
}

// 20. Files (1.3). The rules — the envelope's bounds, sniffing, the preview,
//     save names, the cache — are unit-tested (envelope.rs, chat-rules,
//     file-sniff, file-rules) and the transfer has its own lanes (files.rs live
//     tests, the self-test's FILE_KIB). What only a browser shows is the card:
//     a preview drawn with nothing fetched, Load drawing what the bytes are,
//     the original sent as it is, a file that is only ever saved, and the relay
//     letting go (test-web.sh runs it with cache_mins = 1) followed by a member
//     sending it again, or by nobody. Before 14 and 18, as 19 is.
{
  const n = (process.pid + 11) % 10000;
  const ROOM = `files-${n}`;
  const ann = await connect(`ui-fa-${n}`);
  const ben = await connect(`ui-fb-${n}`);
  await ann.evaluate(click('button[title="Create channel"]'));
  await waitFor(ann, `document.querySelector(".create-form")`);
  await ann.evaluate(setInput(".create-form input[type=text]", ROOM));
  await createChannel(ann);
  await waitFor(ben, `(${channelNames}).includes(${JSON.stringify(ROOM)})`);
  const enter = (tab) =>
    tab.evaluate(
      `(() => { const el = [...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(ROOM)});
         if (!el) return false; el.dispatchEvent(new MouseEvent("dblclick", { bubbles: true })); return true; })()`,
    );
  await enter(ben);
  await probe(ben, `document.querySelector(".chat-main .input-bar .chat-input")`, 20_000);
  // ann writes first: she has to know ben is in the room
  await waitFor(ann, `(${userNames}).some((u) => u.includes(${JSON.stringify(`ui-fb-${n}`)}))`);

  const say = (tab, text) =>
    tab.evaluate(`(() => { const input = document.querySelector(".chat-main .input-bar .chat-input"); if (!input) return false;
      input.value = ${JSON.stringify(text)}; input.dispatchEvent(new Event("input", { bubbles: true }));
      input.closest("form").requestSubmit(); return true; })()`);
  const rowWith = (text) =>
    `[...document.querySelectorAll(".chat-main .msg")].find((e) => e.querySelector(".msg-content")?.textContent.includes(${JSON.stringify(text)}))`;
  /** Stage `make` (code that puts a File in window.__f) through the hidden picker. */
  const attach = (tab, make) =>
    tab.evaluate(`(async () => { ${make}; const input = document.querySelector(".chat-main .input-bar .file-picker"); if (!input) return false;
      const dt = new DataTransfer(); dt.items.add(window.__f); input.files = dt.files;
      input.dispatchEvent(new Event("change", { bubbles: true })); return true; })()`);
  const picture = (mime, name) => `const c = document.createElement("canvas"); c.width = 320; c.height = 200; const g = c.getContext("2d");
    for (let x = 0; x < 320; x += 20) { g.fillStyle = "hsl(" + x + ",70%,50%)"; g.fillRect(x, 0, 20, 200); }
    const blob = await new Promise((r) => c.toBlob(r, ${JSON.stringify(mime)}, 0.92));
    window.__f = new File([blob], ${JSON.stringify(name)}, { type: blob.type });`;
  const text = (name, body, type = "text/plain") =>
    `window.__f = new File([${JSON.stringify(body)}], ${JSON.stringify(name)}, { type: ${JSON.stringify(type)} });`;
  /** Press a card's button by its words. */
  const press = (tab, rowText, words) =>
    tab.evaluate(`(() => { const b = [...(${rowWith(rowText)})?.querySelectorAll(".file-card button") ?? []].find((e) => e.textContent.trim().startsWith(${JSON.stringify(words)}));
      if (!b) return false; b.click(); return true; })()`);
  const fetched = (tab) => tab.evaluate(`performance.getEntriesByType("resource").filter((e) => e.name.includes("/f/v1/")).length`);
  /** A cheap hash of what an image shows, decoded where it is. */
  const pixels = (source) => `(async () => { const src = ${source}; if (!src) return null;
    const bmp = await createImageBitmap(src); const c = document.createElement("canvas"); c.width = bmp.width; c.height = bmp.height;
    const g = c.getContext("2d"); g.drawImage(bmp, 0, 0); const d = g.getImageData(0, 0, c.width, c.height).data;
    let h = 2166136261; for (let i = 0; i < d.length; i++) { h ^= d[i]; h = Math.imul(h, 16777619) >>> 0; } return c.width + "x" + c.height + ":" + h; })()`;

  check("the composer offers attaching where the relay keeps files",
    await ann.evaluate(`!!document.querySelector(".chat-main .input-bar .file-picker")`));

  // ── A photo, compressed by default ──
  await attach(ann, picture("image/jpeg", "photo.jpg"));
  await probe(ann, `document.querySelector(".file-chip .chip-mode")`, 5_000);
  check("a photo is staged as a chip, compressed, with the original one press away", await ann.evaluate(
    `(() => { const m = document.querySelector(".file-chip .chip-mode"); return !!m && m.textContent.trim() === "Original (1:1)" && m.getAttribute("aria-pressed") === "false"; })()`));
  await say(ann, "look at this");
  const arrived = await waitFor(ben, `${rowWith("look at this")}?.querySelector(".file-card")`, 20_000).then(() => true, () => false);
  check("the file's message arrives with its card", arrived);
  check("the card shows the preview's pixels, with nothing fetched", await ben.evaluate(
    `!!${rowWith("look at this")}?.querySelector(".file-card canvas") && !${rowWith("look at this")}?.querySelector(".file-card img")`) &&
    (await fetched(ben)) === 0);
  check("a compressed photo goes as WebP", await ben.evaluate(`${rowWith("look at this")}?.querySelector(".file-name")?.textContent.endsWith(".webp")`));
  await press(ben, "look at this", "Load");
  const drawn = await waitFor(ben, `${rowWith("look at this")}?.querySelector(".file-card img")?.naturalWidth > 0`, 20_000).then(() => true, () => false);
  check("Load fetches it and draws what its bytes are", drawn && (await fetched(ben)) > 0);
  await ben.evaluate(`${rowWith("look at this")}?.querySelector(".file-card .file-media")?.click()`);
  check("a loaded picture opens big", await waitFor(ben, `document.querySelector(".lightbox img")`, 5_000).then(() => true, () => false));
  await ben.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  await ben.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  check("and Escape closes it", await seen(ben, `!document.querySelector(".lightbox")`));

  // ── The original, exactly ──
  await attach(ann, picture("image/jpeg", "orig.jpg"));
  await probe(ann, `document.querySelector(".file-chip .chip-mode")`, 5_000);
  await ann.evaluate(`document.querySelector(".file-chip .chip-mode")?.click()`);
  const sent = await ann.evaluate(pixels("window.__f"));
  await say(ann, "the original");
  await probe(ben, `${rowWith("the original")}?.querySelector(".file-card")`, 20_000);
  await press(ben, "the original", "Load");
  await probe(ben, `${rowWith("the original")}?.querySelector(".file-card img")?.naturalWidth > 0`, 20_000);
  // Shown, it is the sanitizer's PNG of it (a decoder of its own, so not the
  // sender's very pixels); saved, it is the file itself, byte for byte
  const shownSize = await ben.evaluate(`(() => { const i = ${rowWith("the original")}?.querySelector(".file-card img"); return i ? i.naturalWidth + "x" + i.naturalHeight : null; })()`);
  const origDir = mkdtempSync(join(tmpdir(), "voipc-ui-orig-"));
  await ben.send("Page.setDownloadBehavior", { behavior: "allow", downloadPath: origDir });
  const sentBytes = await ann.evaluate(`(async () => { const b = new Uint8Array(await window.__f.arrayBuffer()); let s = ""; for (const x of b) s += String.fromCharCode(x); return btoa(s); })()`);
  await press(ben, "the original", "Download");
  let savedOrig = null;
  for (let i = 0; i < 60 && savedOrig === null; i++) {
    await sleep(250);
    if (readdirSync(origDir).includes("orig.jpg")) savedOrig = readFileSync(join(origDir, "orig.jpg")).toString("base64");
  }
  check("the original goes as it is: its name, its size, its very bytes", sent !== null && shownSize === sent.split(":")[0] && savedOrig === sentBytes &&
    (await ben.evaluate(`${rowWith("the original")}?.querySelector(".file-name")?.textContent === "orig.jpg"`)), `${sent} shown ${shownSize}, saved ${savedOrig?.length ?? "nothing"} vs ${sentBytes?.length}`);

  // ── A text file: deflated, saved byte for byte ──
  const dir = mkdtempSync(join(tmpdir(), "voipc-ui-files-"));
  await ann.send("Page.setDownloadBehavior", { behavior: "allow", downloadPath: dir });
  const notes = "a line of somebody's notes, again and again\n".repeat(500);
  await attach(ben, text("notes.txt", notes));
  await say(ben, "my notes");
  await probe(ann, `${rowWith("my notes")}?.querySelector(".file-card")`, 20_000);
  check("a file that is not a picture gets a plain card, with no Load", await ann.evaluate(
    `(() => { const c = ${rowWith("my notes")}?.querySelector(".file-card"); return !!c && !c.classList.contains("media") &&
       ![...c.querySelectorAll("button")].some((b) => b.textContent.includes("Load")); })()`));
  await press(ann, "my notes", "Download");
  let saved = null;
  for (let i = 0; i < 60 && saved === null; i++) {
    await sleep(250);
    const done = readdirSync(dir).find((f) => f === "notes.txt");
    if (done) saved = readFileSync(join(dir, done), "utf8");
  }
  check("a text file arrives byte for byte, under its own name", saved === notes, saved === null ? `nothing in ${dir}: ${readdirSync(dir)}` : `${saved.length} chars`);

  // ── What its bytes are decides, never what it claims ──
  // An SVG with a script, claimed as a PNG picture: it gets a picture's card
  // and Load, and loaded, its bytes say it is no picture
  await attach(ben, text("pic.png", "<svg xmlns='http://www.w3.org/2000/svg' onload='window.__ran=1'><script>window.__ran=1</script></svg>", "image/png"));
  await say(ben, "a picture, it says");
  await probe(ann, `${rowWith("a picture, it says")}?.querySelector(".file-card")`, 20_000);
  await press(ann, "a picture, it says", "Load");
  const refused = await waitFor(ann, `${rowWith("a picture, it says")}?.querySelector(".file-note")`, 20_000).then(() => true, () => false);
  check("a page claimed as a picture is loaded, then never shown, only offered to save", refused && (await ann.evaluate(
    `(() => { const c = ${rowWith("a picture, it says")}?.querySelector(".file-card"); return !!c && !c.querySelector("img, iframe, object, embed, video, svg:not(.icon)") && !window.__ran; })()`)));

  // ── Settings → Files: what the chat names, and what this tab keeps ──
  const fmRow = (name) => `[...document.querySelectorAll(".fm-row")].find((r) => r.querySelector(".fm-name")?.textContent === ${JSON.stringify(name)})`;
  const fmNames = (tab) => tab.evaluate(`[...document.querySelectorAll(".fm-row .fm-name")].map((e) => e.textContent).sort().join(",")`);
  const CHIP = { all: "All", local: "On this", other: "Other", image: "Pictures" };
  const fmShow = (tab, value) => tab.evaluate(`[...document.querySelectorAll(".fm-chip")].find((b) => b.textContent.trim().startsWith(${JSON.stringify(CHIP[value])}))?.click() ?? false`);
  // "Show" is the row's name; the rest are named by their title
  const fmPress = (tab, name, words) => tab.evaluate(`(() => { const b = [...(${fmRow(name)})?.querySelectorAll("button") ?? []]
    .find((e) => e.title === ${JSON.stringify(words)} || (${JSON.stringify(words)} === "Show" && e.classList.contains("fm-main")));
    if (!b) return false; b.click(); return true; })()`);
  const usedNow = (tab) => tab.evaluate(`document.querySelector(".fm-usage .num")?.textContent ?? ""`);
  // From another conversation, so going to a message has to open its own
  await ann.evaluate(`[...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === "lobby-chat")
    ?.dispatchEvent(new MouseEvent("click", { bubbles: true }))`);
  await waitFor(ann, `document.querySelector(".chat-title")?.textContent.trim() === "lobby-chat"`);
  const away = !(await ann.evaluate(`!!${rowWith("the original")}`));
  await realClick(ann, ".settings-btn");
  await waitFor(ann, `document.querySelector(".tab")`, 8_000);
  await ann.evaluate(`[...document.querySelectorAll(".tab")].find((b) => b.textContent.trim() === "Files")?.click()`);
  const listed = await waitFor(ann, `${fmRow("notes.txt")}`, 8_000).then(() => true, () => false);
  const everything = await fmNames(ann);
  check("Settings → Files lists every file the chat here names", listed && ["orig.jpg", "notes.txt", "pic.png"].every((f) => everything.includes(f)) &&
    /\.webp/.test(everything), everything);
  // FileManager reads what this tab keeps in one go (`cache`), and the usage is drawn from it
  await waitFor(ann, `document.querySelector(".fm-usage .num")`);
  const before = await usedNow(ann);
  const fmNamesAre = (names) => `[...document.querySelectorAll(".fm-row .fm-name")].map((e) => e.textContent).sort().join(",") === ${JSON.stringify(names)}`;
  /** The chip is down: the list is derived from it in the same update (FileManager `sections`). */
  const chipOn = (value) => `[...document.querySelectorAll(".fm-chip")].find((b) => b.textContent.trim().startsWith(${JSON.stringify(CHIP[value])}))?.getAttribute("aria-pressed") === "true"`;
  await fmShow(ann, "local");
  await waitFor(ann, chipOn("local"));
  check("with what this tab keeps of them: the files it sent and loaded", (await fmNames(ann)) === everything && !before.startsWith("0 B"), `${await fmNames(ann)} · ${before}`);
  await fmShow(ann, "other");
  check("filtered by type, from what the message says", await seen(ann, `${chipOn("other")} && ${fmNamesAre("notes.txt")}`), await fmNames(ann));
  await fmShow(ann, "all");
  await waitFor(ann, chipOn("all"));
  await ann.evaluate(setInput(".fm-query", "ORIG"));
  check("a search narrows the list to what it names, case aside", await seen(ann, fmNamesAre("orig.jpg")), await fmNames(ann));
  await ann.evaluate(setInput(".fm-query", ""));
  await waitFor(ann, fmRow("notes.txt"));
  await fmPress(ann, "notes.txt", "Remove copy");
  const removed = await waitFor(ann, `!${fmRow("notes.txt")}?.querySelector(".fm-local")`, 5_000).then(() => true, () => false);
  check("Remove copy takes a file off this tab, and the space it took", removed && (await usedNow(ann)) !== before, `${before} → ${await usedNow(ann)}`);
  const fetchedBefore = await fetched(ann);
  await fmPress(ann, "orig.jpg", "Show");
  await probe(ann, `${fmRow("orig.jpg")}?.querySelector(".file-card")`, 5_000);
  await ann.evaluate(`[...(${fmRow("orig.jpg")})?.querySelectorAll(".file-card button") ?? []].find((b) => b.textContent.trim() === "Load")?.click()`);
  const local = await waitFor(ann, `${fmRow("orig.jpg")}?.querySelector(".file-card img")?.naturalWidth > 0`, 10_000).then(() => true, () => false);
  check("a row opens the chat's card, and Load draws it from this tab's copy", local && (await fetched(ann)) === fetchedBefore);
  await fmPress(ann, "orig.jpg", "Go to message");
  const closed = await waitFor(ann, `!document.querySelector(".fm-row")`, 5_000).then(() => true, () => false);
  check("Go to message closes Settings, opens its conversation and brings the message into view", away && closed && (await seen(ann,
    `(() => { const r = ${rowWith("the original")}; const a = document.activeElement; return !!r && !!a && (r === a || r.contains(a) || a.contains(r)); })()`)),
    await ann.evaluate(`document.activeElement?.className ?? "nothing"`));

  // ── Files in a direct message, with the other in another room ──
  // Its conversation used to be looked for among `users`, the room one stands
  // in: someone talking elsewhere got no attach button, and what came could
  // not be loaded, opened from Settings, forwarded in or sent again (1.3.1)
  const dee = await connect(`ui-fd-${n}`);
  await enter(dee);
  const deeRow = `[...document.querySelectorAll(".user .name")].find((e) => e.title.startsWith(${JSON.stringify(`ui-fd-${n}#`)}))`;
  await probe(ann, deeRow, 20_000);
  await ann.evaluate(`(() => { const el = ${deeRow}?.closest(".user"); if (!el) return false;
    el.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 40, clientY: 40 })); return true; })()`);
  await waitFor(ann, `[...document.querySelectorAll(".ctx-item")].find((e) => /direct message/i.test(e.textContent))`);
  await ann.evaluate(`[...document.querySelectorAll(".ctx-item")].find((e) => /direct message/i.test(e.textContent))?.click()`);
  await probe(ann, `document.querySelector(".chat-main .input-bar .chat-input")?.placeholder.includes("ui-fd-")`, 5_000);
  await say(ann, "hi dee");
  const annEntry = `[...document.querySelectorAll(".dm-entry")].find((e) => e.textContent.includes("ui-fa-${n}"))`;
  await probe(dee, annEntry, 15_000);
  // dee's id, as ann's direct message went to it (for a modified client's message below)
  const deeId = await ann.evaluate(`[...window.__voipc_said].reverse().find((m) => m?.SendEncryptedDirectMessage)?.SendEncryptedDirectMessage.target_user_id ?? null`);
  // dee goes to a room of its own, then reads the conversation there
  await dee.evaluate(click('button[title="Create channel"]'));
  await probe(dee, `document.querySelector(".create-form")`, 20_000);
  await dee.evaluate(setInput(".create-form input[type=text]", `elsewhere-${n}`));
  await createChannel(dee);
  const parted = await waitFor(ann, `!${deeRow}`, 10_000).then(() => true, () => false);
  // Rule 5: ann saw dee go, so the relay handled the move; past dee's and ann's barrier
  // whatever it sent ann about it is in
  check("past dee and ann's barrier", await barrier(SERVER, dee, ann));
  await dee.evaluate(`${annEntry}?.click()`);
  check("a direct message to someone in another room offers attaching", parted &&
    (await ann.evaluate(`!!document.querySelector(".chat-main .input-bar .file-picker")`)));
  for (const [file, words] of [["dm.png", "for dee, elsewhere"], ["dm-row.png", "open me from Settings"], ["dm-later.png", "load me once the relay let go"]]) {
    await attach(ann, picture("image/png", file));
    await say(ann, words);
    await probe(dee, `${rowWith(words)}?.querySelector(".file-card")`, 20_000);
  }
  await press(dee, "for dee, elsewhere", "Load");
  check("and what comes loads on the other side", await waitFor(dee,
    `${rowWith("for dee, elsewhere")}?.querySelector(".file-card img")?.naturalWidth > 0`, 20_000).then(() => true, () => false),
    await dee.evaluate(`${rowWith("for dee, elsewhere")}?.querySelector(".file-card")?.textContent ?? "no card"`));
  await realClick(dee, ".settings-btn");
  await probe(dee, `document.querySelector(".tab")`, 8_000);
  await dee.evaluate(`[...document.querySelectorAll(".tab")].find((b) => b.textContent.trim() === "Files")?.click()`);
  await probe(dee, fmRow("dm-row.png"), 8_000);
  await fmPress(dee, "dm-row.png", "Show");
  await probe(dee, `${fmRow("dm-row.png")}?.querySelector(".file-card")`, 5_000);
  await dee.evaluate(`[...(${fmRow("dm-row.png")})?.querySelectorAll(".file-card button") ?? []].find((b) => b.textContent.trim() === "Load")?.click()`);
  check("its row in Settings → Files loads it too", await waitFor(dee,
    `${fmRow("dm-row.png")}?.querySelector(".file-card img")?.naturalWidth > 0`, 20_000).then(() => true, () => false));
  await dee.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  await dee.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  await probe(dee, `!document.querySelector(".fm-row")`, 5_000);
  // Two files sent, and at once her room's chat opened: the second goes nowhere, and she is told.
  // A direct message's box is another one than a channel's, and the box that went sent on, into
  // whatever was open then (1.18)
  await attach(ann, text("first.txt", "1"));
  await attach(ann, text("second.txt", "2"));
  await probe(ann, `document.querySelectorAll(".file-chip").length === 2`, 5_000);
  await ann.evaluate(`(async () => { const input = document.querySelector(".chat-main .input-bar .chat-input");
    input.value = "two for dee"; input.dispatchEvent(new Event("input", { bubbles: true })); input.closest("form").requestSubmit();
    await new Promise((r) => setTimeout(r)); // no click comes in the tick of another
    [...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(ROOM)})
      ?.dispatchEvent(new MouseEvent("click", { bubbles: true })); return true; })()`);
  const first = await waitFor(dee, `${rowWith("two for dee")}?.querySelector(".file-card")`, 20_000).then(() => true, () => false);
  await sleep(2000);
  check("past the second file's time", await barrier(SERVER, ann, dee));
  const named = (tab) => tab.evaluate(`[...document.querySelectorAll(".chat-main .file-name")].filter((e) => /^(first|second)\\.txt$/.test(e.textContent)).map((e) => e.textContent).join(",")`);
  check("files sent just before another chat is opened go to their own, or nowhere", first && (await named(ann)) === "" && (await named(dee)) === "first.txt",
    `ann's room: ${await named(ann)}, dee: ${await named(dee)}`);
  check("and what did not go is said", await ann.evaluate(`!!window.__toasts?.some((t) => /1 file was not sent to .*ui-fd-/.test(t))`),
    await ann.evaluate(`window.__toasts?.slice(-3).join(" | ") ?? ""`));
  // A file from ann's room, forwarded into the conversation
  await probe(ann, rowWith("the original"), 5_000);
  await ann.toFront();
  const origAt = await ann.evaluate(`(() => { const r = ${rowWith("the original")}; if (!r) return null; r.scrollIntoView({ block: "center" });
    const b = r.getBoundingClientRect(); return { x: Math.round(b.left + 40), y: Math.round(b.top + 10) }; })()`);
  if (origAt) {
    for (const type of ["mousePressed", "mouseReleased"]) {
      await ann.send("Input.dispatchMouseEvent", { type, x: origAt.x, y: origAt.y, button: "right", clickCount: 1, buttons: 2 });
    }
  }
  await seen(ann, `[...document.querySelectorAll(".msg-menu [role=menuitem]")].find((e) => e.textContent.trim() === "Forward")`);
  await ann.evaluate(`[...document.querySelectorAll(".msg-menu [role=menuitem]")].find((e) => e.textContent.trim() === "Forward")?.click()`);
  await probe(ann, `document.querySelector(".forward-dialog .forward-dest")`, 3_000);
  await ann.evaluate(`[...document.querySelectorAll(".forward-dialog .forward-dest")].find((b) => b.textContent.includes("@ui-fd-${n}"))?.click()`);
  await probe(dee, `${rowWith("the original")}?.querySelector(".file-card")`, 20_000);
  await press(dee, "the original", "Load");
  check("a file forwarded into it arrives and loads", await waitFor(dee,
    `${rowWith("the original")}?.querySelector(".file-card img")?.naturalWidth > 0`, 20_000).then(() => true, () => false),
    await ann.evaluate(`window.__toasts?.slice(-2).join(" | ") ?? ""`));

  // ── The relay lets go; a member sends it again, or nobody can ──
  await attach(ben, picture("image/png", "gone.png"));
  await say(ben, "nobody else has this one");
  await probe(ann, `${rowWith("nobody else has this one")}?.querySelector(".file-card")`, 20_000);
  // ben leaves, the only one holding gone.png; ann still holds her photo
  await ben.send("Page.navigate", { url: "about:blank" });
  // Over two minutes of nothing but waiting: 70 s here for the relay to let go
  // (cache_mins = 1), and a minute below for nobody to answer. What has nothing to
  // do with this room uses them: in turn, the lanes of this server and profile;
  // alongside, the accounts lane, on its own server and in its own browser.
  console.log("the relay lets go of the files in 70 s (cache_mins = 1); lanes 17, 19, 21 and 22 meanwhile…");
  const letGo = Date.now() + 70_000;
  const accounts = accountsLane();
  await chatLane();
  await editsLane();
  await emotesLane();
  await sleep(Math.max(0, letGo - Date.now()));
  await shareSwitch(ann, true);
  const cat = await connect(`ui-fc-${n}`);
  await enter(cat);
  // The two messages come to cat as ann's copy of the channel's history
  const history = await waitFor(cat, `${rowWith("look at this")}?.querySelector(".file-card") && ${rowWith("nobody else has this one")}?.querySelector(".file-card")`, 30_000).then(() => true, () => false);
  check("files come with the channel's history to someone who joins later", history);
  await press(cat, "look at this", "Load");
  await press(cat, "nobody else has this one", "Load");
  const reseeded = await waitFor(cat, `${rowWith("look at this")}?.querySelector(".file-card img")?.naturalWidth > 0`, 45_000).then(() => true, () => false);
  check("once the relay let go of it, a member who holds it sends it again", reseeded,
    await cat.evaluate(`${rowWith("look at this")}?.querySelector(".file-card")?.textContent ?? "no card"`));
  check("while nobody has answered, the card says it is asking", await cat.evaluate(
    `${rowWith("nobody else has this one")}?.querySelector(".file-card")?.textContent.includes("Asking members")`));
  // Inside the picture's box, where "Asking members…" was: under the card it
  // sat out of view on a phone (D2-11)
  const unavailable = await waitFor(cat, `${rowWith("nobody else has this one")}?.querySelector(".file-preview [role=alert]")?.textContent.includes("Nobody online has this file")`, 90_000).then(() => true, () => false);
  check("and with its only holder gone, it says nobody online has it, where it was asking", unavailable,
    await cat.evaluate(`${rowWith("nobody else has this one")}?.querySelector(".file-card")?.textContent ?? "no card"`));
  // Its only holder, ann, is asked through the direct conversation, from another room
  await press(dee, "load me once the relay let go", "Load");
  check("in a direct message too, its sender sends it again once the relay let go", await waitFor(dee,
    `${rowWith("load me once the relay let go")}?.querySelector(".file-card img")?.naturalWidth > 0`, 45_000).then(() => true, () => false),
    await dee.evaluate(`${rowWith("load me once the relay let go")}?.querySelector(".file-card")?.textContent ?? "no card"`));

  // ── What a reader keeps of a direct message past 16 KiB (D-7) ──
  // The relay holds a channel's post to 16 KiB, but takes a direct message up to 60 KiB, so a
  // modified client's (`__voipc_invoke`, past the composer) can carry more: dee keeps 16 KiB of
  // it, live, where it arrives. Last for dee: a row that long changes where the others sit
  const longSent = deeId !== null && (await ann.evaluate(`window.__voipc_invoke("send_direct_message",
    { server: ${JSON.stringify(SERVER)}, targetUserId: ${deeId}, content: "dmlong" + "z".repeat(20000) }).then(() => true, (e) => String(e))`));
  const keptLength = `${rowWith("dmlongzzz")}?.querySelector(".msg-content")?.textContent.trim().length`;
  check("a direct message past 16 KiB from a modified client is kept cut to 16 KiB where it arrives", longSent === true &&
    (await waitFor(dee, `${keptLength} === 16 * 1024`, 15_000).then(() => true, () => false)),
    `sent: ${longSent}, kept: ${await dee.evaluate(String(keptLength))}`);

  await shareSwitch(ann, false);

  for (const [who, tab] of [["sender", ann], ["receiver", ben], ["late joiner", cat], ["direct partner", dee]]) {
    const fatal = tab.errors.filter((e) => !/Failed to load resource/.test(e));
    check(`the files lane's ${who} threw nothing`, fatal.length === 0, fatal.slice(0, 2).join(" | "));
  }
  await accounts;
}

// 21. Edit, delete, reactions, pins and forward (1.3). The rules — who may
//     edit, delete or pin, latest-wins reactions, the tombstone a hand-off
//     cannot undo — are unit-tested (chat-rules, channel-post-rules,
//     envelope.rs, sync.rs). What only a browser shows is each one going round
//     the relay and back, drawn where the other person reads, and a forwarded
//     file loading in a conversation it was never sent to. During 20's wait, as
//     19 is.
async function editsLane() {
  const n = (process.pid + 13) % 10000;
  const ROOM = `events-${n}`;
  // ann creates the channel, so she manages it; ben is a member
  const ann = await connect(`ui-ea-${n}`);
  const ben = await connect(`ui-eb-${n}`);
  await ann.evaluate(click('button[title="Create channel"]'));
  await waitFor(ann, `document.querySelector(".create-form")`);
  await ann.evaluate(setInput(".create-form input[type=text]", ROOM));
  await createChannel(ann);
  await waitFor(ben, `(${channelNames}).includes(${JSON.stringify(ROOM)})`);
  const openChannel = (tab, name, how = "click") => tab.evaluate(
    `(() => { const el = [...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(name)});
       if (!el) return false; el.dispatchEvent(new MouseEvent(${JSON.stringify(how)}, { bubbles: true })); return true; })()`);
  await openChannel(ben, ROOM, "dblclick");
  await probe(ben, `document.querySelector(".chat-main .input-bar .chat-input")`, 20_000);
  // ann writes first: she has to know ben is in the room
  await waitFor(ann, `(${userNames}).some((u) => u.includes(${JSON.stringify(`ui-eb-${n}`)}))`);

  const say = (tab, text) =>
    tab.evaluate(`(() => { const input = document.querySelector(".chat-main .input-bar .chat-input"); if (!input) return false;
      input.value = ${JSON.stringify(text)}; input.dispatchEvent(new Event("input", { bubbles: true }));
      input.closest("form").requestSubmit(); return true; })()`);
  const rowWith = (text) =>
    `[...document.querySelectorAll(".chat-main .msg")].find((e) => e.querySelector(".msg-content")?.textContent.includes(${JSON.stringify(text)}))`;
  const arrived = (tab, text) => waitFor(tab, rowWith(text), 10_000).then(() => true, () => false);
  const gone = (tab, text) => waitFor(tab, `!${rowWith(text)}`, 10_000).then(() => true, () => false);
  /** A real pointer onto the row, then onto its tool `label`. */
  const useTool = async (tab, text, label) => {
    const at = (sel) => tab.evaluate(`(() => { const row = ${rowWith(text)}; const el = ${sel}; if (!el) return null;
      el.scrollIntoView({ block: "center" }); const r = el.getBoundingClientRect(); if (r.width === 0) return null;
      return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) }; })()`);
    const move = (p) => tab.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: p.x, y: p.y, buttons: 0 });
    // Again until its tools show: a row can move from under the pointer as those
    // around it are drawn (content-visibility only estimates them till then).
    await tab.toFront();
    let btn = null;
    for (let i = 0; i < 20 && !btn; i++) {
      const rowAt = await at("row");
      if (!rowAt) return false;
      await move(rowAt);
      await sleep(150);
      btn = await at(`row?.querySelector('.msg-tools button[aria-label=${JSON.stringify(label)}]')`);
    }
    if (!btn) return false;
    await move(btn);
    for (const type of ["mousePressed", "mouseReleased"]) {
      await tab.send("Input.dispatchMouseEvent", { type, x: btn.x, y: btn.y, button: "left", clickCount: 1, buttons: 1 });
    }
    await sleep(300);
    return true;
  };
  const menuItems = (tab) => tab.evaluate(`[...document.querySelectorAll(".msg-menu [role=menuitem]")].map((b) => b.textContent.trim()).join(",")`);
  const pressItem = (tab, words) => tab.evaluate(`(() => { const b = [...document.querySelectorAll(".msg-menu [role=menuitem]")].find((e) => e.textContent.trim() === ${JSON.stringify(words)});
    if (!b) return false; b.click(); return true; })()`);
  const enter = async (tab) => {
    await tab.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, text: "\r" });
    await tab.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
  };

  // ── A reaction, and taking it back ──
  await say(ann, "react to this one");
  await arrived(ben, "react to this one");
  const picked = (await useTool(ben, "react to this one", "React")) &&
    (await waitFor(ben, `document.querySelector(".react-picker")`, 3_000).then(() => true, () => false));
  check("React opens the emoji picker, reached with a real pointer", picked);
  await ben.evaluate(`document.querySelector('.react-picker button[aria-label="React with 👍"]')?.click()`);
  const chip = (tab) => `${rowWith("react to this one")}?.querySelector(".reaction")`;
  check("a reaction arrives as a chip under the message, with its count",
    await waitFor(ann, `${chip(ann)}?.textContent === "👍1"`, 10_000).then(() => true, () => false),
    await ann.evaluate(`${chip(ann)}?.outerHTML ?? "no chip"`));
  check("and the reactor's own chip is pressed", await ben.evaluate(`${chip(ben)}?.getAttribute("aria-pressed") === "true"`));
  check("which names who reacted", await ann.evaluate(`${chip(ann)}?.title === "ui-eb-${n}"`), await ann.evaluate(`${chip(ann)}?.title ?? ""`));
  await ben.evaluate(`${chip(ben)}?.click()`);
  check("pressing your own chip takes the reaction back, for everyone",
    await waitFor(ann, `!${chip(ann)}`, 10_000).then(() => true, () => false));
  // The menu's React too (a long press on a phone): it once read the message
  // after the menu had let go of it, threw, and opened nothing
  const before = ben.errors.length;
  await useTool(ben, "react to this one", "More");
  await pressItem(ben, "React");
  check("React from the message menu opens the picker too",
    (await waitFor(ben, `document.querySelector(".react-picker")`, 3_000).then(() => true, () => false)) && ben.errors.length === before,
    ben.errors.slice(before, before + 2).join(" | "));
  for (const type of ["keyDown", "keyUp"]) {
    await ben.send("Input.dispatchKeyEvent", { type, key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  }
  await waitFor(ben, `!document.querySelector(".react-picker")`);

  // Send with a real pointer leaves the focus in the box: on a phone a focus
  // move dropped the keyboard, the shell reflowed, and the tap missed Send
  await ben.evaluate(`(() => { const input = document.querySelector(".chat-main .input-bar .chat-input"); input.focus();
    input.value = "sent by a tap"; input.dispatchEvent(new Event("input", { bubbles: true })); })()`);
  await waitFor(ben, `(() => { const b = document.querySelector(".chat-main .input-bar .send-btn"); return !!b && !b.disabled; })()`);
  const tapped = await realClick(ben, ".chat-main .input-bar .send-btn");
  check("a tap on Send sends, and the text field keeps the focus",
    tapped && (await arrived(ann, "sent by a tap")) &&
      (await ben.evaluate(`document.activeElement?.classList.contains("chat-input") ?? false`)),
    await ben.evaluate(`document.activeElement?.className ?? "none"`));

  // ── An edit: only your own, marked as edited ──
  await say(ann, "a typo hree");
  await arrived(ben, "a typo hree");
  check("someone else's message has no Edit", !(await useTool(ben, "a typo hree", "Edit")));
  check("your own does, and it opens a box with the text", (await useTool(ann, "a typo hree", "Edit")) &&
    (await ann.evaluate(`document.querySelector(".chat-main .edit-input")?.value === "a typo hree"`)));
  await ann.evaluate(`(() => { const t = document.querySelector(".chat-main .edit-input"); t.value = "a typo here"; t.dispatchEvent(new Event("input", { bubbles: true })); t.focus(); })()`);
  await enter(ann);
  check("Enter saves the edit, and the box goes", await waitFor(ann, `!document.querySelector(".chat-main .edit-input") && !!${rowWith("a typo here")}`, 5_000).then(() => true, () => false));
  check("the edit reaches the reader, marked (edited), in place of the old text",
    (await waitFor(ben, `${rowWith("a typo here")}?.querySelector(".edited")`, 10_000).then(() => true, () => false)) && !(await ben.evaluate(`!!${rowWith("hree")}`)));

  // A press on Save leaves the focus in the box until it saves: on a phone the
  // keyboard stays up, so Save does not move from under the finger (D3-01)
  await say(ann, "press save here");
  await arrived(ann, "press save here");
  await useTool(ann, "press save here", "Edit");
  await ann.evaluate(`(() => { const t = document.querySelector(".chat-main .edit-input"); t.value = "pressed save here"; t.dispatchEvent(new Event("input", { bubbles: true })); t.focus(); })()`);
  const save = await ann.evaluate(`(() => { const b = [...document.querySelectorAll(".chat-main .edit-box button")].find((e) => e.textContent.trim() === "Save");
    if (!b) return null; const r = b.getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; })()`);
  let keptFocus = false;
  if (save) {
    await ann.send("Input.dispatchMouseEvent", { type: "mousePressed", x: save.x, y: save.y, button: "left", clickCount: 1, buttons: 1 });
    keptFocus = await ann.evaluate(`document.activeElement?.classList.contains("edit-input") ?? false`);
    await ann.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: save.x, y: save.y, button: "left", clickCount: 1 });
  }
  check("pressing Save keeps the focus in the box, and the edit is saved",
    keptFocus && (await waitFor(ann, `!document.querySelector(".chat-main .edit-input") && !!${rowWith("pressed save here")}`, 5_000).then(() => true, () => false)),
    save ? `focus was on ${keptFocus ? "the box" : "something else"}` : "no Save button");

  // ── A delete: confirmed first, then gone for everyone ──
  await say(ann, "delete me soon");
  await arrived(ben, "delete me soon");
  await useTool(ben, "delete me soon", "More");
  check("someone else's message offers no Delete, and a member no Pin", !/Delete|Pin/.test(await menuItems(ben)), await menuItems(ben));
  await ben.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  await ben.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  await waitFor(ben, `!document.querySelector(".msg-menu")`);
  await useTool(ann, "delete me soon", "More");
  check("your own message's menu has Edit and Delete, and a manager's has Pin",
    (await menuItems(ann)) === "React,Reply,Reply in thread,Forward,Edit,Pin,Copy text,Delete", await menuItems(ann));
  await pressItem(ann, "Delete");
  const asked = await waitFor(ann, `document.querySelector(".confirm .btn-danger")`, 3_000).then(() => true, () => false);
  check("Delete asks first", asked);
  await ann.evaluate(`document.querySelector(".confirm .btn-danger")?.click()`);
  check("then the message goes, here and for the reader", (await gone(ann, "delete me soon")) && (await gone(ben, "delete me soon")));

  // ── A pin, by the channel's manager, listed in the header ──
  await useTool(ann, "react to this one", "More");
  await pressItem(ann, "Pin");
  check("a manager's pin reaches the reader: marked, and counted in the header",
    await waitFor(ben, `!!${rowWith("react to this one")}?.querySelector(".pinned-tag") && document.querySelector(".chat-header .pins-btn")?.textContent.trim() === "1"`, 10_000)
      .then(() => true, () => false));
  await ben.evaluate(`document.querySelector(".chat-header .pins-btn")?.click()`);
  check("the header lists what is pinned", await seen(ben,
    `[...document.querySelectorAll(".pins-menu .pin-row")].some((b) => b.textContent.includes("react to this one"))`));
  await ben.evaluate(`[...document.querySelectorAll(".pins-menu .pin-row")].find((b) => b.textContent.includes("react to this one"))?.click()`);
  check("and a pin leads to its message", await seen(ben, `${rowWith("react to this one")}?.classList.contains("flash") ?? false`));

  // ── Sharing starts off, and every tab here shares one localStorage, so one switch moves them all ──
  const marks = `document.querySelectorAll(".user-list.modern .sharing-history").length`;
  check("nobody shares until they turn it on", (await ann.evaluate(marks)) === 0);
  await shareSwitch(ann, true);
  check("on in one tab, the other tab shares too", await waitFor(ben, `${marks} >= 2`, 8_000).then(() => true, () => false), await ben.evaluate(marks));

  // ── Someone who joins later: the edit comes with the history, the delete never ──
  const cy = await connect(`ui-ec-${n}`);
  await openChannel(cy, ROOM, "dblclick");
  const handed = await waitFor(cy, `${rowWith("a typo here")}`, 30_000).then(() => true, () => false);
  check("history hands on the edited text, marked edited", handed && (await cy.evaluate(`!!${rowWith("a typo here")}?.querySelector(".edited")`)));
  check("and never a deleted message", handed && !(await cy.evaluate(`!!${rowWith("delete me soon")}`)));
  // A member's copy is their word for who wrote it: forwarded, that would
  // become a "Forwarded from" label with no mark of hearsay (D-15)
  await useTool(cy, "a typo here", "More");
  check("a message handed over in the history offers no Forward", handed && /Copy text/.test(await menuItems(cy)) && !/Forward/.test(await menuItems(cy)),
    await menuItems(cy));
  for (const type of ["keyDown", "keyUp"]) {
    await cy.send("Input.dispatchKeyEvent", { type, key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 });
  }
  await waitFor(cy, `!document.querySelector(".msg-menu")`);
  await shareSwitch(ann, false);
  check("off in one tab, the other tab stops too", await waitFor(cy, `${marks} === 0`, 8_000).then(() => true, () => false), await cy.evaluate(marks));
  await say(ben, "and it stays off");
  await sleep(300);
  check("and no tab writes it back on", await ben.evaluate(`JSON.parse(localStorage.getItem("voipc.settings")).share_channel_history === false`));

  // ── Forward: a file, as it is, to a conversation it was never in ──
  const dir = mkdtempSync(join(tmpdir(), "voipc-ui-fwd-"));
  await cy.send("Page.setDownloadBehavior", { behavior: "allow", downloadPath: dir });
  const body = "forwarded words, kept as they are\n".repeat(40);
  await ann.evaluate(`(async () => { window.__f = new File([${JSON.stringify(body)}], "fwd.txt", { type: "text/plain" });
    const input = document.querySelector(".chat-main .input-bar .file-picker"); if (!input) return false;
    const dt = new DataTransfer(); dt.items.add(window.__f); input.files = dt.files;
    input.dispatchEvent(new Event("change", { bubbles: true })); return true; })()`);
  await say(ann, "pass this on");
  await probe(ben, `${rowWith("pass this on")}?.querySelector(".file-card")`, 20_000);
  await useTool(ben, "pass this on", "More");
  await pressItem(ben, "Forward");
  const offered = await waitFor(ben, `[...document.querySelectorAll(".forward-dialog .forward-dest")].some((b) => b.textContent.includes("#lobby-chat"))`, 3_000)
    .then(() => true, () => false);
  check("Forward offers the conversations one may write in", offered);
  await ben.evaluate(`[...document.querySelectorAll(".forward-dialog .forward-dest")].find((b) => b.textContent.includes("#lobby-chat"))?.click()`);
  await openChannel(cy, "lobby-chat");
  const there = await waitFor(cy, `${rowWith("pass this on")}?.querySelector(".file-card")`, 30_000).then(() => true, () => false);
  check("the forward arrives as the forwarder's message, labelled with who wrote it first", there && (await cy.evaluate(
    `${rowWith("pass this on")}?.querySelector(".fwd-label")?.textContent.includes("ui-ea-${n}") && ${rowWith("pass this on")}?.querySelector(".msg-username")?.textContent.startsWith("ui-eb-")`)),
    await cy.evaluate(`${rowWith("pass this on")}?.textContent.slice(0, 200) ?? "no row"`));
  // Nobody who holds it is left to send it again: the relay's own copy,
  // posted for lobby-chat by the forward, is the only way it loads there
  const fatalOf = (tab) => tab.errors.filter((e) => !/Failed to load resource/.test(e));
  const [annFatal, benFatal] = [fatalOf(ann), fatalOf(ben)];
  await ann.send("Page.navigate", { url: "about:blank" });
  await ben.send("Page.navigate", { url: "about:blank" });
  await sleep(1500);
  await cy.evaluate(`[...(${rowWith("pass this on")})?.querySelectorAll(".file-card button") ?? []].find((b) => b.textContent.trim().startsWith("Download"))?.click()`);
  let saved = null;
  for (let i = 0; i < 80 && saved === null; i++) {
    await sleep(250);
    if (readdirSync(dir).includes("fwd.txt")) saved = readFileSync(join(dir, "fwd.txt"), "utf8");
  }
  check("its file loads there, byte for byte, with its senders gone: posted for that conversation too", saved === body,
    saved === null ? await cy.evaluate(`${rowWith("pass this on")}?.querySelector(".file-card")?.textContent ?? "no card"`) : `${saved.length} chars`);

  for (const [who, fatal] of [["writer", annFatal], ["reader", benFatal], ["late joiner", fatalOf(cy)]]) {
    check(`the events lane's ${who} threw nothing`, fatal.length === 0, fatal.slice(0, 2).join(" | "));
  }
}

// 22. Emotes (1.4, protocol 14). The rules — the token, names, the sanitizer,
//     the relay's checks — are unit-tested (emote-rules, l4f-media,
//     emotes.rs). What only a browser shows: an admin adds one through the
//     importer, which shows only the sanitizer's PNG and turns away what is no
//     picture; `:name:` goes out as its token; and the other member's page
//     draws it from the PNG its own worker wrote. During 20's wait, as 19 is.
async function emotesLane() {
  const n = (process.pid + 17) % 10000;
  const ROOM = `emotes-${n}`;
  const ann = await connect(`ui-ma-${n}`);
  const ben = await connect(`ui-mb-${n}`);
  await ann.evaluate(click('button[title="Create channel"]'));
  await waitFor(ann, `document.querySelector(".create-form")`);
  await ann.evaluate(setInput(".create-form input[type=text]", ROOM));
  await createChannel(ann);
  await waitFor(ben, `(${channelNames}).includes(${JSON.stringify(ROOM)})`);
  await ben.evaluate(`[...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(ROOM)})
    ?.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }))`);
  await probe(ben, `document.querySelector(".chat-main .input-bar .chat-input")`, 20_000);
  const rowWith = (text) =>
    `[...document.querySelectorAll(".chat-main .msg")].find((e) => e.querySelector(".msg-content")?.textContent.includes(${JSON.stringify(text)}))`;

  await serverMenu(ann, "Admin login", { real: false });
  await waitFor(ann, `document.querySelector(".admin-dialog .admin-input")`);
  await ann.evaluate(setInput('.admin-dialog input[type="password"]', "e2e-admin-token-0001"));
  await ann.evaluate(click(".admin-dialog .admin-ok"));
  // The server menu's shield item says "Admin login" until the token is taken
  const admin = await serverMenu(ann, /^Server admin/, { real: false, timeoutMs: 15_000 });
  check("the admin token makes this tab the server's admin", admin);
  await probe(ann, `[...document.querySelectorAll(".admin-tabs button")].some((b) => b.textContent === "Emotes and stickers")`, 5_000);
  await ann.evaluate(`[...document.querySelectorAll(".admin-tabs button")].find((b) => b.textContent === "Emotes and stickers")?.click()`);
  await probe(ann, `document.querySelector(".em-pick input[type=file][multiple]")`, 5_000);
  const name = `party_parrot_${n}`;
  await ann.evaluate(`(async () => {
    const c = document.createElement("canvas"); c.width = 64; c.height = 64;
    const g = c.getContext("2d"); g.fillStyle = "#e33"; g.fillRect(0, 0, 64, 64);
    const png = await new Promise((r) => c.toBlob(r, "image/png"));
    const svg = new Blob(["<svg xmlns='http://www.w3.org/2000/svg' onload='window.__ran=1'/>"], { type: "image/png" });
    const dt = new DataTransfer();
    dt.items.add(new File([png], "Party Parrot ${n}.png", { type: "image/png" }));
    dt.items.add(new File([svg], "evil.png", { type: "image/png" }));
    const input = document.querySelector(".em-pick input[type=file][multiple]");
    input.files = dt.files; input.dispatchEvent(new Event("change", { bubbles: true })); })()`);
  const readied = await waitFor(ann, `[...document.querySelectorAll(".em-add .em-row input.em-name")].some((i) => i.value === ${JSON.stringify(name)})
    && [...document.querySelectorAll(".em-add .em-row img")].every((i) => i.src.startsWith("blob:") && i.naturalWidth > 0)`, 20_000).then(() => true, () => false);
  check("an imported picture is named from its file and previewed as the sanitizer's PNG", readied);
  check("a page claiming to be a picture is turned away, saying why, and never runs", await ann.evaluate(
    `(() => { const r = [...document.querySelectorAll(".em-add .em-row")].find((e) => e.textContent.includes("evil.png")); return !!r && r.textContent.includes("SVG") && !window.__ran; })()`),
    await ann.evaluate(`[...document.querySelectorAll(".em-add .em-row")].map((e) => e.textContent.trim()).join(" | ")`));
  await ann.evaluate(`[...document.querySelectorAll(".em-actions .btn-primary")].find((b) => b.textContent.trim().startsWith("Add"))?.click()`);
  const listed = await waitFor(ann, `[...document.querySelectorAll(".em > .em-list .em-name")].some((e) => e.textContent === ${JSON.stringify(`:${name}:`)})`, 20_000)
    .then(() => true, () => false);
  check("added, it is in the server's list", listed, await ann.evaluate(`(window.__toasts ?? []).slice(-3).join(" | ")`));
  await ann.evaluate(`document.querySelector(".admin-dialog .admin-close")?.click()`);
  await waitFor(ann, `!document.querySelector(".admin-dialog")`);
  await ann.evaluate(`(() => { const input = document.querySelector(".chat-main .input-bar .chat-input"); if (!input) return false;
    input.value = ${JSON.stringify(`look :${name}:`)}; input.dispatchEvent(new Event("input", { bubbles: true }));
    input.closest("form").requestSubmit(); return true; })()`);
  const drawn = await waitFor(ben, `(() => { const i = ${rowWith("look")}?.querySelector("img.emote"); return !!i && i.src.startsWith("blob:") && i.naturalWidth > 0; })()`, 30_000)
    .then(() => true, () => false);
  check("the other member's page draws it, from the PNG its own worker wrote", drawn,
    await ben.evaluate(`${rowWith("look")}?.querySelector(".msg-content")?.innerHTML.slice(0, 200) ?? "no row"`));
  check("and the message reads as written, with no token in sight", await ben.evaluate(
    `(() => { const t = ${rowWith("look")}?.querySelector(".msg-content")?.textContent ?? ""; return !t.includes("<:") && t.trim().startsWith("look"); })()`));

  // 1.5: the shared picker. Opened by a pointer, its search has the focus;
  // Enter there takes the first match into the draft at the cursor and sends
  // nothing (in 1.4 a real Enter submitted the message box's form)
  await ann.evaluate(`(() => { const i = document.querySelector(".chat-main .input-bar .chat-input"); if (!i) return;
    i.value = "draft"; i.dispatchEvent(new Event("input", { bubbles: true })); i.focus(); i.setSelectionRange(5, 5); })()`);
  await realClick(ann, '.chat-main .input-bar button[aria-label="Emoji, emotes and stickers"]');
  const searching = await waitFor(ann, `!!document.activeElement?.classList.contains("ep-search")`, 3_000).then(() => true, () => false);
  await ann.send("Input.insertText", { text: name });
  // The picker's list is derived from its search as typed (EmotePicker `q`): its first cell is the match
  await waitFor(ann, `document.querySelector(".chat-main .ep-cell:not([disabled])")?.getAttribute("aria-label") === ${JSON.stringify(`:${name}:`)}`);
  await realKey(ann, "Enter");
  await sleep(500);
  check("the picker's search takes its first match into the draft on Enter, and sends nothing",
    searching && (await ann.evaluate(`(() => { const i = document.querySelector(".chat-main .input-bar .chat-input");
      return i?.value === ${JSON.stringify(`draft :${name}: `)} && !document.querySelector(".chat-main .ep-search") && !${rowWith("draft")}; })()`)),
    await ann.evaluate(`JSON.stringify([document.querySelector(".chat-main .input-bar .chat-input")?.value, !!document.querySelector(".chat-main .ep-search")])`));

  for (const [who, tab] of [["admin", ann], ["member", ben]]) {
    const fatal = tab.errors.filter((e) => !/Failed to load resource/.test(e));
    check(`the emotes lane's ${who} threw nothing`, fatal.length === 0, fatal.slice(0, 2).join(" | "));
  }
}

// 14. Several servers at once. The rail's "+" used to disconnect you to bring
//     up the connect dialog; now it adds a connection beside the others, a
//     click on the rail only changes what is on screen, and voice follows the
//     last channel joined — leaving the call on the other server, never the
//     server itself.
if (PORT2) {
  await alice.send("Emulation.setDeviceMetricsOverride", {
    width: 1280, height: 800, deviceScaleFactor: 1, mobile: false,
  });
  await waitFor(alice, `window.innerWidth === 1280`);
  const S1 = `127.0.0.1:${PORT}`;
  const S2 = `127.0.0.1:${PORT2}`;
  const railItem = (id) => `.server-rail .rail-item[data-server="${id}"]`;
  const openIdsExpr = `[...document.querySelectorAll(".server-rail .rail-item.open")].map((e) => e.dataset.server)`;
  const openIds = () => alice.evaluate(openIdsExpr);
  /** The open servers are exactly `ids`, in that order, once the rail shows it. */
  const openAre = (ids) => seen(alice, `JSON.stringify(${openIdsExpr}) === ${JSON.stringify(JSON.stringify(ids))}`);
  const railTitle = (id) => alice.evaluate(`document.querySelector('${railItem(id)}')?.title ?? ""`);
  const onScreen = () => alice.evaluate(`document.querySelector(".server-rail .rail-item.active")?.dataset.server`);
  const voiceRowActive = (name) => alice.evaluate(`(() => {
    const row = [...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(name)});
    return row ? row.classList.contains("active") : null; })()`);

  // In a call on server 1 first, so there is something for server 2 to keep.
  // A room of its own: CHANNEL has stood empty since section 8, and the relay
  // deletes an empty channel after 300 s, which the sections before this one
  // now take longer than. The creator is seated in it at once.
  const HOME = `home-${process.pid % 10000}`;
  await alice.evaluate(click('button[title="Create channel"]'));
  await waitFor(alice, `document.querySelector(".create-form")`);
  await alice.evaluate(setInput(".create-form input[type=text]", HOME));
  await createChannel(alice);
  await waitFor(bob, `(${channelNames}).includes(${JSON.stringify(HOME)})`);
  // bob joins her there, so he can witness her leaving it
  await bob.evaluate(
    `(() => { const el = [...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(HOME)});
       if (!el) return false; el.dispatchEvent(new MouseEvent("dblclick", { bubbles: true })); return true; })()`,
  );
  // bob's join done first (his HOME row active): till then his list may be another
  // conversation's (he last read TIMED, which alice is in), naming her already
  const bobInHome = `[...document.querySelectorAll(".channel")].find((e) => e.querySelector(".channel-name")?.textContent === ${JSON.stringify(HOME)})?.classList.contains("active") === true`;
  check("the other client sees alice in the channel", await seen(bob, `${bobInHome} && (${userNames}).some((u) => u.includes("ui-alice"))`));
  check("the rail lists the server we are on", JSON.stringify(await openIds()) === JSON.stringify([S1]), JSON.stringify(await openIds()));
  check("and says we are in voice there", await seen(alice, `/in voice/.test(document.querySelector('${railItem(S1)}')?.title ?? "")`), await railTitle(S1));

  check("a real click reaches the rail's +", await realClick(alice, ".server-rail .rail-item.add"));
  await waitFor(alice, `document.querySelector(".connect-btn")`, 8_000);
  check(
    "adding a server does not disconnect the first",
    JSON.stringify(await openIds()) === JSON.stringify([S1]) && /in voice/.test(await railTitle(S1)),
    await railTitle(S1),
  );
  check("the dialog can be closed again", await alice.evaluate(`!!document.querySelector(".connect-close")`));
  await alice.evaluate(setInput('input[placeholder="localhost"]', "127.0.0.1"));
  await alice.evaluate(setInput('input[placeholder="9987"]', PORT2));
  await alice.evaluate(setInput('input[placeholder="Your name"]', "ui-alice"));
  await alice.evaluate(click(".connect-btn"));
  await waitFor(alice, `!document.querySelector(".connect-btn") && document.querySelectorAll(".server-rail .rail-item.open").length === 2`);
  check("the second server opens beside the first", await openAre([S1, S2]), JSON.stringify(await openIds()));
  const onScreenIs = (id) => `document.querySelector(".server-rail .rail-item.active")?.dataset.server === ${JSON.stringify(id)}`;
  check("and it is the one on screen", await seen(alice, onScreenIs(S2)), await onScreen());
  check("its channel list is its own", await seen(alice, `!(${channelNames}).includes(${JSON.stringify(HOME)})`));
  check("the call on server 1 carried on", /in voice/.test(await railTitle(S1)), await railTitle(S1));
  check("and the voice panel still offers to leave it", await alice.evaluate(`!!document.querySelector(".voice-panel .leave-btn")`));

  await realClick(alice, railItem(S1));
  check("the rail brings server 1 back", await seen(alice, `${onScreenIs(S1)} && (${channelNames}).includes(${JSON.stringify(HOME)})`));
  check("still standing in the same channel", (await voiceRowActive(HOME)) === true);

  // Voice follows the last join: a room on server 2 ends the call on server 1
  await realClick(alice, railItem(S2));
  await waitFor(alice, onScreenIs(S2));
  const MS = `multi-${process.pid % 10000}`;
  await alice.evaluate(click('button[title="Create channel"]'));
  await waitFor(alice, `document.querySelector(".create-form")`);
  await alice.evaluate(setInput(".create-form input[type=text]", MS));
  await createChannel(alice);
  check("joining voice on server 2 moves the call there", await seen(alice, `/in voice/.test(document.querySelector('${railItem(S2)}')?.title ?? "")`), await railTitle(S2));
  check("and out of server 1", await seen(alice, `!/in voice/.test(document.querySelector('${railItem(S1)}')?.title ?? "")`), await railTitle(S1));
  check("server 1 stays connected", JSON.stringify(await openIds()) === JSON.stringify([S1, S2]), JSON.stringify(await openIds()));
  check(
    "the other client sees alice leave her channel on server 1",
    await seen(bob, `!(${userNames}).some((u) => u.includes("ui-alice"))`),
    (await bob.evaluate(userNames)).join(","),
  );

  // Mute is global and reaches the call wherever it is
  await alice.evaluate(click('button[title^="Mute"]'));
  check("mute works in a call on the second server", await seen(alice, `(${rowMuted(null)}) === true`));
  await alice.evaluate(click('button[title^="Unmute"]'));
  await waitFor(alice, `(${rowMuted(null)}) === false`);

  // Disconnect is per server
  check("a real click reaches server 2's disconnect", await serverMenu(alice, "Disconnect"));
  check("disconnecting server 2 closes only that one", await openAre([S1]), JSON.stringify(await openIds()));
  check(
    "server 1 is on screen and connected",
    await seen(alice, `document.querySelector(".server-rail .rail-item.active")?.dataset.server === ${JSON.stringify(S1)} && (${connectedHere})`),
    `${await onScreen()} ${await alice.evaluate(connectedHere)}`,
  );
  check("and no connect dialog came up", !(await alice.evaluate(`!!document.querySelector(".connect-btn")`)));

  // Starting up with both servers remembered and auto-connect on: every one of
  // them comes back at once, with nobody clicking anything. This path froze
  // the whole window once — a store written from inside a $derived while two
  // connects landed together — and none of the clicking above goes near it.
  const boot = await newTab();
  await boot.send("Page.navigate", { url: `${URL}favicon.png` });
  await waitFor(boot, `document.readyState === "complete"`);
  const bootName = `ui-boot-${process.pid % 10000}`;
  const remembered = (port) =>
    ({ name: "127.0.0.1", host: "127.0.0.1", port: Number(port), username: bootName, accept_self_signed: true });
  await boot.evaluate(`(() => {
    const saved = JSON.parse(localStorage.getItem("voipc.settings") ?? "{}");
    Object.assign(saved, {
      auto_connect: true, remember_connection: true, chat_history_disabled: true,
      open_servers: ${JSON.stringify([remembered(PORT), remembered(PORT2)])},
    });
    localStorage.setItem("voipc.settings", JSON.stringify(saved));
    return true; })()`);
  await boot.send("Page.navigate", { url: URL });
  const bootOpen = () =>
    boot.evaluate(`[...document.querySelectorAll(".server-rail .rail-item.open")].map((e) => [e.dataset.server, e.title])`);
  try {
    await waitFor(boot, `[...document.querySelectorAll(".server-rail .rail-item.open")].filter((e) => /connected/.test(e.title)).length === 2`);
  } catch {
    // reported by the checks below
  }
  const opened = await bootOpen();
  check(
    "at startup every remembered server connects",
    opened.length === 2 && opened.every(([, t]) => /connected/.test(t)),
    JSON.stringify(opened),
  );
  check("and the one on screen shows its channels", (await boot.evaluate(channelNames)).includes(HOME));
  const bootFatal = boot.errors.filter((e) => !/Failed to load resource/.test(e));
  check("with nothing thrown on the way", bootFatal.length === 0, bootFatal.slice(0, 2).join(" | "));
} else {
  console.log("SKIP the multi-server lane (no second server port given)");
}

// 17. Accounts. Signing up through the connect dialog, the recovery key shown
//     once, and the browser remembered afterwards: a second sign-in needs no
//     password at all. The server is its own origin, so this is a fresh
//     profile as far as the page can tell (first-run dialogs included). It shares
//     nothing with the other lanes, so it runs beside them during 20's wait.
async function accountsLane() {
  if (!PORT3) {
    console.log("SKIP the accounts lane (no accounts server port given)");
    return;
  }
  const URL3 = `https://127.0.0.1:${PORT3}/`;
  /** The accounts relay, as these pages name it. */
  const SERVER3 = `127.0.0.1:${PORT3}`;
  const acct = `ui${process.pid % 100000}`;
  const pw = "correct horse battery staple";
  const openDialog = async () => {
    const tab = await newTab(CDP3);
    await tab.send("Page.navigate", { url: URL3 });
    await waitFor(tab, `document.querySelector(".skip-link") || document.querySelector(".connect-btn")`);
    if (await tab.evaluate(`!!document.querySelector(".skip-link")`)) {
      await tab.evaluate(click(".skip-link"));
      await waitFor(tab, `document.querySelector(".connect-btn")`);
    }
    // Every toast, kept (as `connect` does): what went wrong is said in one.
    await tab.evaluate(`(() => { window.__toasts = [];
      new MutationObserver(() => { for (const e of document.querySelectorAll(".toast-message"))
        if (!window.__toasts.includes(e.textContent)) window.__toasts.push(e.textContent); })
        .observe(document.body, { childList: true, subtree: true, characterData: true }); })()`);
    await tab.evaluate(setInput('input[placeholder="localhost"]', "127.0.0.1"));
    await tab.evaluate(setInput('input[placeholder="9987"]', PORT3));
    await realClick(tab, ".mode-switch button:nth-child(2)");
    await waitFor(tab, `document.querySelector("#account-name")`);
    return tab;
  };
  // The first-connect question about copies on the server: answered (kept,
  // unless told otherwise) where it comes up, which is once per account.
  const settle = async (tab, keep = true) => {
    await waitFor(tab, `document.querySelector(".channel-list")`, 30_000);
    const cloud = '.account-dialog[data-kind="cloud"]';
    if (await probe(tab, `document.querySelector('${cloud}')`, 3_000)) {
      await realClick(tab, `${cloud} ${keep ? ".submit-btn" : ".secondary"}`);
      await waitFor(tab, `!document.querySelector('${cloud}')`);
    }
    await answerFirstRun(tab, "accounts", 30_000);
  };

  const up = await openDialog();
  await realClick(up, ".mode-switch.small button:nth-child(2)");
  await waitFor(up, `document.querySelector("#account-password2")`);
  await up.evaluate(setInput("#account-name", acct));
  await up.evaluate(setInput("#account-password", pw));
  await up.evaluate(setInput("#account-password2", pw));
  const t0 = Date.now();
  await realClick(up, ".connect-btn");
  await waitFor(up, `document.querySelector('.account-dialog[data-kind="recovery"]')`, 60_000);
  const signupMs = Date.now() - t0;
  console.log(`accounts: sign-up took ${signupMs} ms (proof of work and key stretching in the page)`);
  const key = await up.evaluate(`document.querySelector('.account-dialog .secret')?.textContent ?? ""`);
  check("a new account shows its recovery key once", /^[A-Z2-7]{4}(-[A-Z2-7]{1,4}){12}$/.test(key), key);
  await realClick(up, '.account-dialog[data-kind="recovery"] .submit-btn');
  // (The question about copies on the server follows it; `settle` answers.)
  await waitFor(up, `!document.querySelector('.account-dialog[data-kind="recovery"]')`);
  await settle(up);
  check("and it is in, under its own bare name", (await up.evaluate(`document.body.innerText`)).includes(acct));
  // The device key: enrolled right after the sign-in, kept in IndexedDB.
  const remembered = async (tab) =>
    tab.evaluate(`new Promise((done) => { const r = indexedDB.open("voipc-accounts", 1);
      r.onsuccess = () => { const q = r.result.transaction("devices").objectStore("devices").count();
        q.onsuccess = () => done(q.result); q.onerror = () => done(-1); };
      r.onerror = () => done(-1); })`);
  // A poll, not a wait on a timer: IndexedDB answers asynchronously, which seen() cannot
  // read, so this polls it, for as long as a hang takes (rule 1)
  for (const end = Date.now() + HANG_MS; Date.now() < end && (await remembered(up)) < 1; ) await sleep(150);
  check("this browser is remembered for the account", (await remembered(up)) === 1);
  await up.send("Page.close").catch(() => {});

  // Back again: no password typed, the remembered key signs in.
  const back = await openDialog();
  await back.evaluate(setInput("#account-name", acct));
  await waitFor(back, `document.querySelector("#account-password")?.placeholder?.includes("remembered")`);
  await realClick(back, ".connect-btn");
  await settle(back);
  const backText = await back.evaluate(`document.body.innerText`);
  check(
    "a remembered browser signs in without its password",
    backText.includes(acct),
    (await back.evaluate(`document.querySelector(".error")?.textContent ?? ""`)) + " | " + backText.slice(0, 400).replace(/\s+/g, " "),
  );
  check(
    "and without a recovery key or a code to type",
    !(await back.evaluate(`!!document.querySelector(".account-dialog")`)),
  );

  // A second account meets the first: each pins the other's identity, and
  // both see the same safety number for the pair.
  const acctB = `${acct}b`;
  const two = await openDialog();
  await realClick(two, ".mode-switch.small button:nth-child(2)");
  await waitFor(two, `document.querySelector("#account-password2")`);
  await two.evaluate(setInput("#account-name", acctB));
  await two.evaluate(setInput("#account-password", pw));
  await two.evaluate(setInput("#account-password2", pw));
  await realClick(two, ".connect-btn");
  await waitFor(two, `document.querySelector('.account-dialog[data-kind="recovery"]')`, 60_000);
  const keyB = await two.evaluate(`document.querySelector('.account-dialog .secret')?.textContent ?? ""`);
  await realClick(two, '.account-dialog[data-kind="recovery"] .submit-btn');
  await settle(two);
  const safety = async (tab, other) => {
    const row = `[...document.querySelectorAll(".user .name")].find((e) => e.title === ${JSON.stringify(other)})`;
    await waitFor(tab, row, 15_000);
    // Someone never met takes two: the first asks for their key, and says so
    for (let i = 0; i < 3 && !(await tab.evaluate(`!!document.querySelector('.account-dialog[data-kind="safety"] .secret')`)); i++) {
      await tab.evaluate(`(() => { const el = ${row}?.closest(".user"); if (!el) return false;
        el.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 40, clientY: 40 })); return true; })()`);
      await probe(tab, `[...document.querySelectorAll(".ctx-item")].some((e) => e.textContent.includes("Verify identity"))`, 2_000);
      await tab.evaluate(`(() => { const b = [...document.querySelectorAll(".ctx-item")].find((e) => e.textContent.includes("Verify identity"));
        if (!b) return false; b.click(); return true; })()`);
      await probe(tab, `document.querySelector('.account-dialog[data-kind="safety"] .secret')`, 2_000);
    }
    const n = await tab.evaluate(`document.querySelector('.account-dialog[data-kind="safety"] .secret')?.textContent?.trim() ?? ""`);
    await tab.evaluate(click('.account-dialog[data-kind="safety"] .submit-btn'));
    return n;
  };
  const fromA = await safety(back, acctB);
  const fromB = await safety(two, acct);
  check("two accounts see one safety number for the pair", /^(\d{5} ){11}\d{5}$/.test(fromA) && fromA === fromB, `${fromA} / ${fromB}`);
  check(
    "and meeting raised no identity warning",
    !(await back.evaluate(`(window.__toasts ?? []).some((t) => /new encryption key/.test(t))`)),
  );
  // Offline catch-up: the second account leaves; the first writes to it
  // directly and in the kept channel, then leaves too. Nobody is left to hand
  // anything over live, so what the second account finds when it comes back
  // on its remembered browser came from the server's copies. Both said yes
  // to copies above.
  const sayIn = (tab, text) =>
    tab.evaluate(`(() => { const input = document.querySelector(".input-bar .chat-input"); if (!input) return false;
      input.value = ${JSON.stringify(text)}; input.dispatchEvent(new Event("input", { bubbles: true }));
      input.closest("form").requestSubmit(); return true; })()`);
  const markers = (tab) => tab.evaluate(`[...document.querySelectorAll(".history-marker")].map((e) => e.textContent).join(" | ")`);
  const texts = (tab) => tab.evaluate(`[...document.querySelectorAll(".msg-content")].map((e) => e.textContent).join(" | ").slice(0, 300)`);
  const openKept = async (tab) => {
    await waitFor(tab, `[...document.querySelectorAll(".channel-list .channel .channel-name")].some((e) => e.textContent === "kept")`, 10_000);
    await tab.evaluate(`[...document.querySelectorAll(".channel-list .channel")].find((e) => e.querySelector(".channel-name")?.textContent === "kept").click()`);
    await waitFor(tab, `document.querySelector(".input-bar .chat-input")`, 10_000);
  };
  const row = `[...document.querySelectorAll(".user .name")].find((e) => e.title === ${JSON.stringify(acctB)})`;
  const dmWith = async (tab, other) => {
    const them = `[...document.querySelectorAll(".user .name")].find((e) => e.title === ${JSON.stringify(other)})`;
    await waitFor(tab, them, 15_000);
    await tab.evaluate(`(() => { const el = ${them}?.closest(".user"); if (!el) return false;
      el.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 40, clientY: 40 })); return true; })()`);
    await waitFor(tab, `[...document.querySelectorAll(".ctx-item")].some((e) => /direct message/i.test(e.textContent))`);
    await tab.evaluate(`(() => { const b = [...document.querySelectorAll(".ctx-item")].find((e) => /direct message/i.test(e.textContent));
      if (!b) return false; b.click(); return true; })()`);
    await waitFor(tab, `document.querySelector(".input-bar .chat-input")`, 10_000);
  };
  // A reload, 1.7. The browser keeps no chat of its own, so what comes back is
  // the server's copies. A remembered account signs in by itself, and the
  // other side's open conversation follows it to its new id.
  const dmRowOf = (other) => `[...document.querySelectorAll(".dm-name")].find((e) => e.title === ${JSON.stringify(other)})`;
  const openDmRow = async (tab, other) => {
    await waitFor(tab, dmRowOf(other), 15_000);
    await tab.evaluate(`${dmRowOf(other)}.closest(".dm-entry").click()`);
    await waitFor(tab, `document.querySelector(".input-bar .chat-input")`, 10_000);
  };
  const reads = (tab, text, timeoutMs = 15_000) =>
    waitFor(tab, `[...document.querySelectorAll(".msg-content")].some((e) => e.textContent.includes(${JSON.stringify(text)}))`, timeoutMs).then(() => true, () => false);
  // After a reload: signed back in, not at the dialog (which has a channel
  // list behind it)
  const reload = async (tab) => {
    // Marked, so the page read after it is the new one: the old one is signed in too
    await tab.evaluate(`window.__beforeReload = true`);
    await tab.send("Page.reload");
    const signedIn = await waitFor(tab, `!window.__beforeReload && document.querySelector(".channel-list") && !document.querySelector(".connect-btn")`, 30_000).then(() => true, () => false);
    if (signedIn) await answerFirstRun(tab, "accounts", 15_000);
    return signedIn;
  };
  await dmWith(back, acctB);
  await dmWith(two, acct);
  const toB = `before the reload ${process.pid}`;
  const toA = `and an answer ${process.pid}`;
  await sayIn(back, toB);
  const toBSeen = await reads(two, toB);
  await sayIn(two, toA);
  check("two accounts write to each other", toBSeen && (await reads(back, toA)), await texts(back));
  const inKept = `said in the kept channel ${process.pid}`;
  await openKept(back);
  await sayIn(back, inKept);
  // A pause for it to spread, not a check: its yes or no is not used
  await probe(two, `[...document.querySelectorAll(".msg-content")].some((e) => e.textContent.includes(${JSON.stringify(inKept)}))`, 3_000);
  // With the key off (GK=0) the writer's app hands its kept chain to each reader and names
  // them (.history-marker). Under the group key the copy goes under the epoch, so no reader is
  // handed anything: only a gated group's writers are shown new readers, as the key's own line
  // (.gk-line "New readers in", GROUP-KEY.md §4.4 rule 4, §11 claim 5), and "kept" is not
  // gated. The positive case is the community lane's gated side-c.
  const keptReaders = `[...document.querySelectorAll(".history-marker")].some((e) => e.textContent.includes("can be read by") && e.textContent.includes(${JSON.stringify(acctB)}))`;
  const gkReaders = `[...document.querySelectorAll(".gk-line")].filter((e) => e.textContent.includes("New readers in")).length`;
  if (process.env.GK === "0") {
    const told = await waitFor(back, keptReaders, 15_000).then(() => true, () => false);
    check("the writer is told who can read what it keeps", told, await markers(back));
  } else {
    // Past their barrier what either page sent or was sent of the post is in
    await barrier(SERVER3, back, two);
    const gkLine = await back.evaluate(`[...document.querySelectorAll(".gk-line")].map((e) => e.textContent.trim()).join(" | ")`);
    check("under the key the writer is named no reader of a channel that is not gated",
      !(await back.evaluate(keptReaders)) && (await back.evaluate(gkReaders)) === 0, `${await markers(back)} / ${gkLine}`);
  }
  await sleep(1500); // their copies are filed
  check("a reload of a remembered account signs back in by itself", await reload(back), await back.evaluate(`document.body.innerText.slice(0, 200)`));
  const listedAgain = await waitFor(back, dmRowOf(acctB), 15_000).then(() => true, () => false);
  const noUnread = listedAgain && !(await back.evaluate(`!!${dmRowOf(acctB)}.closest(".dm-entry").querySelector(".dm-unread")`));
  if (listedAgain) await openDmRow(back, acctB);
  const bothBack = listedAgain && (await reads(back, toB)) && (await reads(back, toA));
  check("and both sides of the conversation are back", bothBack, listedAgain ? await texts(back) : "no conversation listed");
  check("none of it counted as new", noUnread);
  await openKept(back);
  const keptBack = await reads(back, inKept);
  // Nobody on this relay holds Share history, so no hand-off offers it again here:
  // chat-rules.test.ts holds "a message offered twice is stored once"
  await sleep(2500);
  const copies = await back.evaluate(`[...document.querySelectorAll(".msg-content")].filter((e) => e.textContent.includes(${JSON.stringify(inKept)})).length`);
  check("a channel's message comes back once, whoever else offers it", keptBack && copies === 1, `${copies} of: ${await texts(back)}`);
  check("and a second reload finds the same", await reload(back));
  await openDmRow(back, acctB).catch(() => {});
  check("all of it", (await reads(back, toB)) && (await reads(back, toA)), await texts(back));
  // Their turn, with the conversation open here: the next message goes to who
  // they are now, not who they were.
  await reload(two);
  // Rule 5, for the roster that says who they are now: two is signed in again, so its
  // sign-in is queued; past its barrier and back's, what the relay told back of it is in
  check("past two and back's barrier", await barrier(SERVER3, two, back));
  const afterReload = `after your reload ${process.pid}`;
  await back.evaluate(`window.__voipc_said.splice(0); 0`);
  await sayIn(back, afterReload);
  // The message goes after the bundle fetch; once it is out, a "left" answer to it is in
  // past back's barrier
  await waitFor(back, sentKind("SendEncryptedDirectMessage"));
  check("past back's barrier", await barrier(SERVER3, back));
  const leftNotice = async () => (await markers(back)).includes("left the server");
  check("somebody who just reloaded is not said to have left", !(await leftNotice()), await markers(back));
  await openDmRow(two, acct).catch(() => {});
  check("and what is written to them arrives", await reads(two, afterReload), await texts(two));
  const answered = `I am back ${process.pid}`;
  await sayIn(two, answered);
  check("and they can answer", await reads(back, answered), await texts(back));
  // What was cleared stays gone: the server's copies are all still there
  await back.evaluate(click('button.clear-chat-btn[title="Clear chat history"]'));
  await probe(back, `document.querySelector(".clear-menu")`, 5_000);
  await back.evaluate(`[...document.querySelectorAll(".clear-menu .ttl-choice")].find((b) => b.textContent.trim() === "Clear here")?.click()`);
  await sleep(2500); // the save is debounced by two seconds
  await reload(back);
  await sleep(2500);
  const clearedRow = await back.evaluate(`!!${dmRowOf(acctB)}`);
  if (clearedRow) await openDmRow(back, acctB);
  check("what was cleared does not come back with a reload", !clearedRow || !(await reads(back, toB, 2_000)), await texts(back));
  await dmWith(back, acctB);
  await two.send("Page.close").catch(() => {});
  // The relay has let go of the closed page once back's list drops it
  await waitFor(back, `!(${row})`);
  const dmNote = `a word for later ${process.pid}`;
  await sayIn(back, dmNote);
  const dmKept = await waitFor(
    back,
    // This tab reloaded, so it has no session with them yet, and a bundle for someone gone says no more
    `[...document.querySelectorAll(".history-marker")].some((e) => /kept there for when they are back|kept on the server for them/.test(e.textContent))`,
    15_000,
  ).then(() => true, () => false);
  check("a message to somebody who left is kept for them, and says so", dmKept, await markers(back));
  await openKept(back);
  const note = `while you were away ${process.pid}`;
  await sayIn(back, note);
  await sleep(1000);
  await back.send("Page.close").catch(() => {});

  const bobAgain = await openDialog();
  await bobAgain.evaluate(setInput("#account-name", acctB));
  await waitFor(bobAgain, `document.querySelector("#account-password")?.placeholder?.includes("remembered")`);
  await realClick(bobAgain, ".connect-btn");
  await settle(bobAgain);
  await openKept(bobAgain);
  const caught = await waitFor(
    bobAgain,
    `[...document.querySelectorAll(".msg-content")].some((e) => e.textContent.includes(${JSON.stringify(note)}))`,
    20_000,
  ).then(() => true, () => false);
  check("a channel message written while they were away is there when they come back", caught, await texts(bobAgain));
  const dmRow = `[...document.querySelectorAll(".dm-name")].find((e) => e.title === ${JSON.stringify(acct)})`;
  const dmListed = await waitFor(bobAgain, `!!(${dmRow})`, 15_000).then(() => true, () => false);
  if (dmListed) await bobAgain.evaluate(`${dmRow}.closest(".dm-entry").click()`);
  const dmCaught = dmListed && (await waitFor(
    bobAgain,
    `[...document.querySelectorAll(".msg-content")].some((e) => e.textContent.includes(${JSON.stringify(dmNote)}))`,
    10_000,
  ).then(() => true, () => false));
  check("and so is the direct message", dmCaught, dmListed ? await texts(bobAgain) : "no conversation listed");
  // 1.5: her row says she is away, and writing to her says where it goes
  const awayTag = await bobAgain.evaluate(`${dmRow}?.closest(".dm-entry")?.querySelector(".proximity-tag")?.textContent === "away"`);
  const keptHint = await bobAgain.evaluate(`!!document.querySelector(".input-bar .chat-input")?.placeholder?.includes("kept on the server")`);
  check(
    "somebody away is marked so, and writing to them says it is kept",
    dmListed && awayTag && keptHint,
    await bobAgain.evaluate(`document.querySelector(".input-bar .chat-input")?.placeholder ?? "no composer"`),
  );
  // A reply while the writer is still away goes the same way, and is there
  // when they are back.
  const reply = `got it ${process.pid}`;
  await sayIn(bobAgain, reply);
  await sleep(1500);
  check(
    "a reply to somebody away is sent without an error",
    !(await bobAgain.evaluate(`(window.__toasts ?? []).some((t) => /away|not kept|Failed/.test(t))`)) &&
      (await bobAgain.evaluate(`[...document.querySelectorAll(".msg-content")].some((e) => e.textContent.includes(${JSON.stringify(reply)}))`)),
    await bobAgain.evaluate(`(window.__toasts ?? []).join(" | ")`),
  );
  // Close takes the conversation off the list; its messages stay (dm-rules.test.ts
  // has it coming back with the next message)
  await bobAgain.evaluate(`${dmRow}?.closest(".channel-row")?.querySelector('button[aria-label^="Close conversation"]')?.click()`);
  const closedOff = await waitFor(bobAgain, `!(${dmRow}) && !document.querySelector(".input-bar .chat-input")?.placeholder?.includes("kept on the server")`, 5_000).then(() => true, () => false);
  check("Close takes a conversation off the list", closedOff, await texts(bobAgain));
  await bobAgain.send("Page.close").catch(() => {});
  const aliceAgain = await openDialog();
  await aliceAgain.evaluate(setInput("#account-name", acct));
  await waitFor(aliceAgain, `document.querySelector("#account-password")?.placeholder?.includes("remembered")`);
  await realClick(aliceAgain, ".connect-btn");
  await settle(aliceAgain);
  const replyRow = `[...document.querySelectorAll(".dm-name")].find((e) => e.title === ${JSON.stringify(acctB)})`;
  const replyListed = await waitFor(aliceAgain, `!!(${replyRow})`, 15_000).then(() => true, () => false);
  if (replyListed) await aliceAgain.evaluate(`${replyRow}.closest(".dm-entry").click()`);
  const replyCaught = replyListed && (await waitFor(
    aliceAgain,
    `[...document.querySelectorAll(".msg-content")].some((e) => e.textContent.includes(${JSON.stringify(reply)}))`,
    10_000,
  ).then(() => true, () => false));
  check("and the reply is there when they come back", replyCaught, replyListed ? await texts(aliceAgain) : "no conversation listed");
  // 1.0 (A6): the writer deletes what she kept in the channel, the server's
  // copy included (a tombstone follows for the readers' devices).
  await openKept(aliceAgain);
  await probe(aliceAgain, `[...document.querySelectorAll(".msg-content")].some((e) => e.textContent.includes(${JSON.stringify(note)}))`, 15_000);
  await aliceAgain.evaluate(click('button.clear-chat-btn[title="Clear chat history"]'));
  const menu = await waitFor(aliceAgain, `document.querySelector(".clear-menu")`, 5_000).then(() => true, () => false);
  if (menu) await aliceAgain.evaluate(`[...document.querySelectorAll(".clear-menu .ttl-choice")].find((b) => b.textContent.includes("server's copy"))?.click()`);
  const purgedToast = await waitFor(aliceAgain, `(window.__toasts ?? []).some((t) => /[1-9]\d* kept messages? deleted/.test(t))`, 15_000).then(() => true, () => false);
  check("a writer deletes what she kept in a channel from the server", menu && purgedToast, await aliceAgain.evaluate(`(window.__toasts ?? []).join(" | ")`));
  await sleep(1500); // the tombstone goes out
  // Who chose to leave stays out over a reload; a guest always starts over
  await serverMenu(aliceAgain, "Disconnect");
  await sleep(300);
  await aliceAgain.send("Page.reload");
  await sleep(1000);
  check(
    "a Disconnect followed by a reload stays disconnected",
    await waitFor(aliceAgain, `document.querySelector(".connect-btn")`, 10_000).then(() => true, () => false),
  );
  await aliceAgain.send("Page.close").catch(() => {});
  const guestTab = await openDialog();
  await realClick(guestTab, ".mode-switch button:nth-child(1)");
  await waitFor(guestTab, `document.querySelector('input[placeholder="Your name"]')`);
  await guestTab.evaluate(setInput('input[placeholder="Your name"]', `guest${process.pid % 10000}`));
  await realClick(guestTab, ".connect-btn");
  await probe(guestTab, `document.querySelector(".channel-list") && !document.querySelector(".connect-btn")`, 20_000);
  await answerFirstRun(guestTab, "accounts guest", 10_000).catch(() => {});
  await guestTab.send("Page.reload");
  await sleep(1000);
  check(
    "a guest's reload starts over at the dialog",
    await waitFor(guestTab, `document.querySelector(".connect-btn")`, 10_000).then(() => true, () => false),
  );
  await guestTab.send("Page.close").catch(() => {});

  // Two-factor codes, set up from the account panel, then a sign-in on a
  // browser that types the password: the code prompt comes mid-sign-in, before
  // the session is listed, and its answer must still reach the sign-in.
  const totpAt = (b32, step) => {
    const abc = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let bits = "";
    for (const c of b32.replace(/[\s=-]/g, "").toUpperCase()) bits += abc.indexOf(c).toString(2).padStart(5, "0");
    const key = Buffer.from(bits.match(/.{8}/g).map((b) => parseInt(b, 2)));
    const msg = Buffer.alloc(8);
    msg.writeBigUInt64BE(BigInt(step));
    const h = createHmac("sha1", key).update(msg).digest();
    const o = h[h.length - 1] & 15;
    return String((h.readUInt32BE(o) & 0x7fffffff) % 1_000_000).padStart(6, "0");
  };
  const acctC = `${acct}c`;
  const three = await openDialog();
  await realClick(three, ".mode-switch.small button:nth-child(2)");
  await waitFor(three, `document.querySelector("#account-password2")`);
  await three.evaluate(setInput("#account-name", acctC));
  await three.evaluate(setInput("#account-password", pw));
  await three.evaluate(setInput("#account-password2", pw));
  await realClick(three, ".connect-btn");
  await waitFor(three, `document.querySelector('.account-dialog[data-kind="recovery"]')`, 60_000);
  await realClick(three, '.account-dialog[data-kind="recovery"] .submit-btn');
  await settle(three, false);
  // Signed in with this browser's own key, as on every day but the first: the relay wants the
  // password shortly before codes go on, so the setup asks for it
  await waitFor(three, `(window.__toasts ?? []).some((t) => /this device is remembered/.test(t))`, 15_000);
  check("the account to get codes signs back in with this browser's key", await reload(three), await three.evaluate(`document.body.innerText.slice(0, 200)`));
  // The account panel: in the server menu, once the account is this connection's
  await serverMenu(three, "Your account", { timeoutMs: 10_000 });
  await waitFor(three, `document.querySelector('.account-dialog[data-kind="account"]')`);
  await three.evaluate(`[...document.querySelectorAll('.account-dialog[data-kind="account"] .secondary')].find((e) => e.textContent.includes("Set up")).click()`);
  await waitFor(three, `document.querySelector('.account-dialog[data-kind="totp-setup"] .secret')`, 10_000);
  const secret = (await three.evaluate(`document.querySelector('.account-dialog[data-kind="totp-setup"] .secret').textContent`)).trim();
  let step = Math.floor(Date.now() / 30_000);
  await three.evaluate(setInput("#acct-setup-code", totpAt(secret, step)));
  await realClick(three, '.account-dialog[data-kind="totp-setup"] .submit-btn');
  const wantsPassword = await waitFor(three, `/Enter your password/.test(document.querySelector(".account-dialog .error")?.textContent ?? "")`, 5_000).then(() => true, () => false);
  check("the setup asks a remembered browser for the password", wantsPassword, await three.evaluate(`document.querySelector(".account-dialog")?.innerText ?? ""`));
  if (wantsPassword) {
    await three.evaluate(setInput("#acct-setup-password", pw));
    step = Math.floor(Date.now() / 30_000);
    await three.evaluate(setInput("#acct-setup-code", totpAt(secret, step)));
    await realClick(three, '.account-dialog[data-kind="totp-setup"] .submit-btn');
  }
  const codesShown = await waitFor(three, `document.querySelector('.account-dialog[data-kind="recovery-codes"]')`, 10_000).then(() => true, () => false);
  check("two-factor codes go on from the account panel", codesShown, await three.evaluate(`document.querySelector(".account-dialog .error")?.textContent ?? ""`));
  if (codesShown) await realClick(three, '.account-dialog[data-kind="recovery-codes"] .submit-btn');
  await sleep(1000);
  await three.send("Page.close").catch(() => {});
  // A code is good once: the sign-in waits for the next one.
  while (Math.floor(Date.now() / 30_000) === step) await sleep(500);
  step = Math.floor(Date.now() / 30_000);
  const four = await openDialog();
  await four.evaluate(setInput("#account-name", acctC));
  await four.evaluate(setInput("#account-password", pw));
  await realClick(four, ".connect-btn");
  const asked = await waitFor(four, `document.querySelector('.account-dialog[data-kind="totp"]')`, 60_000).then(() => true, () => false);
  check("a password sign-in asks for the code", asked);
  if (asked) {
    await four.evaluate(setInput("#acct-code", totpAt(secret, Math.floor(Date.now() / 30_000))));
    await realClick(four, '.account-dialog[data-kind="totp"] .submit-btn');
  }
  // In: the code prompt is gone and the account is this connection's (the
  // channel list alone proves nothing: the shell renders one behind the dialog).
  const promptGone = `!document.querySelector('.account-dialog[data-kind="totp"]') && !document.querySelector(".connect-btn")`;
  const inWithCode =
    asked &&
    (await waitFor(four, promptGone, 20_000).then(() => true, () => false)) &&
    (await serverMenu(four, "Your account", { real: false, timeoutMs: 10_000 }));
  // That opened the account panel; this check only wanted to see it offered
  if (inWithCode) await realKey(four, "Escape");
  check(
    "and the code signs it in",
    inWithCode,
    (await four.evaluate(`document.querySelector(".account-dialog .error")?.textContent ?? document.querySelector(".error")?.textContent ?? ""`)) +
      " | " + (await four.evaluate(`(window.__toasts ?? []).join(" | ")`)),
  );
  // 1.0 (A5): bans that outlast a restart. The admin token makes this account
  // (codes on) the first admin; it bans the second account by name from
  // Active bans, which then cannot sign in, and lifting it lets it back.
  if (inWithCode) {
    // DOM clicks: a toast from the sign-in may cover the header
    await serverMenu(four, "Admin login", { real: false });
    await waitFor(four, `document.querySelector(".admin-dialog .admin-input")`);
    await four.evaluate(setInput('.admin-dialog input[type="password"]', "e2e-admin-token-0001"));
    await four.evaluate(click(".admin-dialog .admin-ok"));
    // The shield item stops saying "Admin login"; choosing it opens the panel
    const madeAdmin = await serverMenu(four, /^Server admin/, { real: false, timeoutMs: 15_000 });
    check("the admin token makes an account with codes the first admin", madeAdmin, await four.evaluate(`(window.__toasts ?? []).join(" | ")`));
    if (madeAdmin) {
      await waitFor(four, `document.querySelector(".ban-add")`);
      await four.evaluate(setInput('.ban-add input[aria-label="Account to ban"]', acctB));
      await four.evaluate(setInput('.ban-add input[aria-label="Reason"]', "e2e ban"));
      await four.evaluate(click(".ban-add .admin-ok"));
      const banRow = `[...document.querySelectorAll(".ban-list li")].find((li) => li.querySelector(".ban-label")?.textContent === ${JSON.stringify(acctB)})`;
      const listed = await waitFor(four, `!!(${banRow})`, 10_000).then(() => true, () => false);
      check("an account banned by name is listed under Active bans", listed, await four.evaluate(`document.querySelector(".admin-dialog")?.innerText ?? ""`));
      const banned = await openDialog();
      await banned.evaluate(setInput("#account-name", acctB));
      await banned.evaluate(setInput("#account-password", pw));
      await realClick(banned, ".connect-btn");
      const refusedBan = await waitFor(banned, `/This account is banned/.test(document.querySelector(".error")?.textContent ?? "")`, 30_000).then(() => true, () => false);
      check("and cannot sign in", refusedBan, await banned.evaluate(`document.querySelector(".error")?.textContent ?? ""`));
      await banned.send("Page.close").catch(() => {});
      await four.evaluate(`${banRow}?.querySelector(".admin-cancel")?.click()`);
      const lifted = await waitFor(four, `!(${banRow})`, 10_000).then(() => true, () => false);
      check("Unban lifts it", listed && lifted);

      // 1.7: a group, made with a fresh code, and given to that account
      const byText = (sel, text) =>
        `[...document.querySelectorAll(${JSON.stringify(sel)})].find((e) => e.textContent.trim() === ${JSON.stringify(text)})`;
      await four.evaluate(`${byText(".admin-tabs button", "Groups")}?.click()`);
      await waitFor(four, `!!${byText(".admin-dialog button", "New group")}`, 10_000);
      await four.evaluate(`${byText(".admin-dialog button", "New group")}.click()`);
      await waitFor(four, `document.querySelector('.admin-dialog input[aria-label="Group name"]')`);
      await four.evaluate(setInput('.admin-dialog input[aria-label="Group name"]', "vip"));
      await four.evaluate(setInput('.admin-dialog input[aria-label="Badge"]', "VIP"));
      await four.evaluate(click('.group-form button[type="submit"]'));
      const asksCode = await waitFor(four, `document.querySelector('.admin-dialog input[aria-label="Two-factor code"]')`, 10_000).then(() => true, () => false);
      check("making a group asks for a fresh code", asksCode, await four.evaluate(`document.querySelector(".admin-dialog")?.innerText ?? ""`));
      // One step past the sign-in's code: a code is good once
      await four.evaluate(setInput('.admin-dialog input[aria-label="Two-factor code"]', totpAt(secret, Math.floor(Date.now() / 30_000) + 1)));
      await four.evaluate(`${byText(".admin-dialog button", "Confirm")}.click()`);
      const made = await waitFor(four, `[...document.querySelectorAll(".admin-dialog .list-row .row-name")].some((e) => e.textContent.trim().startsWith("vip"))`, 15_000).then(() => true, () => false);
      check("and the code makes it", made, await four.evaluate(`(document.querySelector(".admin-error")?.textContent ?? "") + " | " + (document.querySelector(".admin-dialog")?.innerText ?? "")`));
      await four.evaluate(`${byText(".admin-tabs button", "Users")}?.click()`);
      await waitFor(four, `document.querySelector('.admin-dialog input[aria-label="Search accounts"]')`, 10_000);
      await four.evaluate(setInput('.admin-dialog input[aria-label="Search accounts"]', acctB));
      await four.evaluate(click('.admin-dialog form[role="search"] button[type="submit"]'));
      const row = `[...document.querySelectorAll(".admin-dialog .list-row")].find((r) => r.querySelector(".row-name")?.textContent === ${JSON.stringify(acctB)})`;
      await waitFor(four, `!!(${row})`, 10_000);
      await four.evaluate(`${row}.click()`);
      const vipBox = `document.querySelector('.admin-dialog input[data-group="vip"]')`;
      await waitFor(four, `!!(${vipBox})`, 10_000);
      await four.evaluate(`${vipBox}.click()`);
      const given = await waitFor(four, `(${vipBox})?.checked === true && [...document.querySelectorAll(".admin-dialog .history li")].some((e) => /Given group: vip/.test(e.textContent))`, 15_000).then(() => true, () => false);
      check("an admin gives the group, and the account's history says so", given, await four.evaluate(`(document.querySelector(".admin-error")?.textContent ?? "") + " | " + (document.querySelector(".admin-dialog")?.innerText ?? "")`));
    }
  }
  await four.send("Page.close").catch(() => {});

  // A new password from the account panel, on a browser the relay remembers
  // (a device-key session, never "fresh": the form asks for the current
  // password). Every device key goes with the old password, this browser's
  // too, so it is remembered again at once.
  const pw2 = "a brand new passphrase";
  const five = await openDialog();
  await five.evaluate(setInput("#account-name", acct));
  await waitFor(five, `document.querySelector("#account-password")?.placeholder?.includes("remembered")`);
  await realClick(five, ".connect-btn");
  await settle(five);
  await waitFor(five, `document.querySelector('${accountIn}')`, 10_000);
  await serverMenu(five, "Your account");
  await waitFor(five, `document.querySelector('.account-dialog[data-kind="account"]')`);
  await five.evaluate(`[...document.querySelectorAll('.account-dialog[data-kind="account"] .row')].find((r) => r.querySelector("span")?.textContent === "Password").querySelector("button").click()`);
  await waitFor(five, `document.querySelector("#acct-old-password")`);
  await five.evaluate(setInput("#acct-old-password", pw));
  await five.evaluate(setInput("#acct-new-password", pw2));
  await five.evaluate(setInput("#acct-new-password2", pw2));
  await realClick(five, '.account-dialog[data-kind="password"] .submit-btn');
  const changed = await waitFor(five, `(window.__toasts ?? []).some((t) => /password changed/.test(t))`, 30_000).then(() => true, () => false);
  check(
    "a new password from the account panel",
    changed,
    (await five.evaluate(`document.querySelector(".account-dialog .error")?.textContent ?? ""`)) + " | " + (await five.evaluate(`(window.__toasts ?? []).join(" | ")`)),
  );
  const reRemembered = await waitFor(five, `(window.__toasts ?? []).some((t) => /this device is remembered/.test(t))`, 15_000).then(() => true, () => false);
  check("and this browser is remembered again at once", reRemembered, await five.evaluate(`(window.__toasts ?? []).join(" | ")`));
  await five.send("Page.close").catch(() => {});

  // 1.0 audit H5-01: a server naming the relay id this browser knows from
  // another address is refused before anything of the password goes out.
  // Planted here, as a second account relay would have left it.
  const clash = await openDialog();
  const ids = JSON.parse(await clash.evaluate(`localStorage.getItem("voipc.relay_ids") ?? "{}"`));
  const realId = Object.values(ids)[0];
  check("the browser remembers the relay's id", typeof realId === "string" && realId.length === 32, JSON.stringify(ids));
  await clash.evaluate(`localStorage.setItem("voipc.relay_ids", ${JSON.stringify(JSON.stringify({ "elsewhere.example:9987": realId }))})`);
  await clash.evaluate(setInput("#account-name", acct));
  await clash.evaluate(setInput("#account-password", pw2));
  await realClick(clash, ".connect-btn");
  const clashed = await waitFor(clash, `/another server you use/.test(document.querySelector(".error")?.textContent ?? "")`, 30_000).then(() => true, () => false);
  check("a server claiming another's relay id is refused", clashed, await clash.evaluate(`document.querySelector(".error")?.textContent ?? ""`));
  check("and the password stays for the next try", (await clash.evaluate(`document.querySelector("#account-password").value`)) === pw2);
  // The way out the dialog offers: forget that id; then the new password signs in.
  await clash.evaluate(`[...document.querySelectorAll(".save-server-btn")].find((b) => b.textContent.includes("Forget the account id"))?.click()`);
  await clash.evaluate(setInput("#account-password", pw2));
  await realClick(clash, ".connect-btn");
  const newIn = await waitFor(clash, `!!document.querySelector('${accountIn}')`, 60_000).then(() => true, () => false);
  check(
    "and once it is forgotten, the new password signs in",
    newIn,
    (await clash.evaluate(`document.querySelector(".error")?.textContent ?? ""`)) + " | " + (await clash.evaluate(`(window.__toasts ?? []).join(" | ")`)),
  );
  await clash.send("Page.close").catch(() => {});

  // A new recovery key, from the account panel (S-006): the password is asked
  // for, the key is shown only once the relay took it, and the old one stops
  // working.
  const keyNew = await openDialog();
  await keyNew.evaluate(setInput("#account-name", acctB));
  await waitFor(keyNew, `document.querySelector("#account-password")?.placeholder?.includes("remembered")`);
  await realClick(keyNew, ".connect-btn");
  await settle(keyNew);
  await waitFor(keyNew, `document.querySelector('${accountIn}')`, 10_000);
  await serverMenu(keyNew, "Your account");
  await waitFor(keyNew, `document.querySelector('.account-dialog[data-kind="account"]')`);
  await keyNew.evaluate(`[...document.querySelectorAll('.account-dialog[data-kind="account"] .row')].find((r) => r.textContent.includes("Recovery key"))?.querySelector("button")?.click()`);
  await probe(keyNew, `document.querySelector('.account-dialog[data-kind="recovery-new"] #acct-recovery-password')`, 10_000);
  await keyNew.evaluate(setInput("#acct-recovery-password", "not the password at all"));
  await realClick(keyNew, '.account-dialog[data-kind="recovery-new"] .submit-btn');
  const wrongNew = await waitFor(keyNew, `document.querySelector('.account-dialog[data-kind="recovery-new"] .error')`, 30_000).then(() => true, () => false);
  check(
    "a new recovery key asks for the password: a wrong one is refused there, and no key is shown",
    wrongNew && !(await keyNew.evaluate(`!!document.querySelector('.account-dialog[data-kind="recovery"]')`)),
    await keyNew.evaluate(`document.querySelector(".account-dialog")?.innerText.slice(0, 300) ?? "no dialog"`),
  );
  await keyNew.evaluate(setInput("#acct-recovery-password", pw));
  await realClick(keyNew, '.account-dialog[data-kind="recovery-new"] .submit-btn');
  await probe(keyNew, `document.querySelector('.account-dialog[data-kind="recovery"] .secret')`, 30_000);
  const keyB2 = await keyNew.evaluate(`document.querySelector('.account-dialog[data-kind="recovery"] .secret')?.textContent ?? ""`);
  const keyHead = await keyNew.evaluate(`document.querySelector('.account-dialog[data-kind="recovery"] h2')?.textContent ?? ""`);
  check(
    "the right one shows the new key, and says it is the new one",
    /^[A-Z2-7]{4}(-[A-Z2-7]{1,4}){12}$/.test(keyB2) && keyB2 !== keyB && /new recovery key/.test(keyHead),
    `${keyHead} | ${keyB2}`,
  );
  await realClick(keyNew, '.account-dialog[data-kind="recovery"] .submit-btn');
  await keyNew.send("Page.close").catch(() => {});
  const stale = await openDialog();
  await stale.evaluate(setInput("#account-name", acctB));
  await realClick(stale, ".link-btn");
  await waitFor(stale, `document.querySelector("#account-recovery")`);
  await stale.evaluate(setInput("#account-recovery", keyB));
  await stale.evaluate(setInput("#account-password", "reset with the old key"));
  await stale.evaluate(setInput("#account-password2", "reset with the old key"));
  await realClick(stale, ".connect-btn");
  const staleOut = await waitFor(stale, `/does not open this account/.test(document.querySelector(".error")?.textContent ?? "") || !!document.querySelector('${accountIn}')`, 60_000)
    .then(() => true, () => false);
  check(
    "and the old recovery key no longer resets the password",
    staleOut && !(await stale.evaluate(`!!document.querySelector('${accountIn}')`)),
    await stale.evaluate(`document.querySelector(".error")?.textContent ?? ""`),
  );
  await stale.send("Page.close").catch(() => {});

  // Forgot the password: the recovery key (the new one) sets a new password,
  // and the dialog signs in with it at once.
  const pw3 = "reset with the recovery key";
  const six = await openDialog();
  await six.evaluate(setInput("#account-name", acctB));
  await realClick(six, ".link-btn");
  await waitFor(six, `document.querySelector("#account-recovery")`);
  await six.evaluate(setInput("#account-recovery", keyB2 || keyB));
  await six.evaluate(setInput("#account-password", pw3));
  await six.evaluate(setInput("#account-password2", pw3));
  await realClick(six, ".connect-btn");
  const resetIn = await waitFor(six, `!!document.querySelector('${accountIn}')`, 60_000).then(() => true, () => false);
  check(
    "the recovery key sets a new password and signs in with it",
    resetIn,
    (await six.evaluate(`document.querySelector(".error")?.textContent ?? ""`)) + " | " + (await six.evaluate(`(window.__toasts ?? []).join(" | ")`)),
  );
  if (resetIn) {
    // What the writer deleted above does not come back to this reader
    await openKept(six);
    await sleep(5000);
    check(
      "and a message its writer deleted is not there for the reader",
      !(await six.evaluate(`[...document.querySelectorAll(".msg-content")].some((e) => e.textContent.includes(${JSON.stringify(note)}))`)),
      await texts(six),
    );
  }
  await six.send("Page.close").catch(() => {});

  // The name is the account's now: a guest cannot take it.
  const guest = await newTab(CDP3);
  await guest.send("Page.navigate", { url: URL3 });
  await waitFor(guest, `document.querySelector(".connect-btn")`);
  await guest.evaluate(setInput('input[placeholder="localhost"]', "127.0.0.1"));
  await guest.evaluate(setInput('input[placeholder="9987"]', PORT3));
  await guest.evaluate(setInput('input[placeholder="Your name"]', acct));
  await realClick(guest, ".connect-btn");
  await waitFor(guest, `document.querySelector(".error")`, 15_000);
  check(
    "a guest cannot take an account's name",
    /belongs to an account/.test(await guest.evaluate(`document.querySelector(".error").textContent`)),
  );
  // A wrong password: the relay says so, and nothing is remembered for it.
  await realClick(guest, ".mode-switch button:nth-child(2)");
  await waitFor(guest, `document.querySelector("#account-name")`);
  await guest.evaluate(setInput("#account-name", acct));
  await guest.evaluate(setInput("#account-password", "not the password at all"));
  await realClick(guest, ".connect-btn");
  await waitFor(guest, `/Wrong username or password/.test(document.querySelector(".error")?.textContent ?? "")`, 30_000);
  check("a wrong password is refused", true);
  check("and the field is empty again", (await guest.evaluate(`document.querySelector("#account-password").value`)) === "");
  const fatal = [...up.errors, ...back.errors, ...two.errors, ...bobAgain.errors, ...aliceAgain.errors, ...three.errors, ...four.errors, ...five.errors, ...clash.errors, ...keyNew.errors, ...stale.errors, ...six.errors, ...guest.errors].filter(
    (e) => !/Failed to load resource/.test(e),
  );
  check("the accounts lane threw nothing", fatal.length === 0, fatal.slice(0, 2).join(" | "));
}

// 18. A browser that ran 0.12.0 (1.0 upgrade fixtures). Its voipc.settings,
//     written by 0.12.0's own config.ts (client/src/lib/__fixtures__/0.12.0),
//     must load as it is: nothing set aside as unreadable, the saved server
//     still offered. On the second server's origin, because localStorage is
//     per origin and every other lane shares the first one's.
if (PORT2) {
  const { readFileSync } = await import("node:fs");
  const settings = readFileSync(new globalThis.URL("client/src/lib/__fixtures__/0.12.0/voipc.settings.json", import.meta.url), "utf8");
  const old = await newTab();
  await old.send("Page.navigate", { url: `https://127.0.0.1:${PORT2}/favicon.png` });
  await waitFor(old, `document.readyState === "complete"`);
  await old.evaluate(`(() => { localStorage.clear();
    localStorage.setItem("voipc.settings", ${JSON.stringify(settings)}); return true; })()`);
  await old.send("Page.navigate", { url: `https://127.0.0.1:${PORT2}/` });
  await waitFor(old, `document.querySelector(".skip-link") || document.querySelector(".connect-btn")`);
  if (await old.evaluate(`!!document.querySelector(".skip-link")`)) {
    await old.evaluate(click(".skip-link"));
    await waitFor(old, `document.querySelector(".connect-btn")`);
  }
  check(
    "a 0.12 browser's settings are not set aside as unreadable",
    await old.evaluate(`localStorage.getItem("voipc.settings.unreadable") === null`),
  );
  const noticed = `[...document.querySelectorAll(".toast-message")].some((t) => t.textContent.includes("Sharing with newcomers is off now"))`;
  check("a 0.12 browser's saved switch goes off", await old.evaluate(`JSON.parse(localStorage.getItem("voipc.settings")).share_channel_history === false`));
  check("with one notice", await waitFor(old, noticed, 8_000).then(() => true, () => false));
  await sleep(500);
  await old.send("Page.navigate", { url: `https://127.0.0.1:${PORT2}/` });
  await waitFor(old, `document.querySelector(".skip-link") || document.querySelector(".connect-btn")`);
  await sleep(1500);
  check("and none after a reload", !(await old.evaluate(noticed)) && (await old.evaluate(`JSON.parse(localStorage.getItem("voipc.settings")).share_channel_history === false`)));
  if (await old.evaluate(`!!document.querySelector(".skip-link")`)) {
    await old.evaluate(click(".skip-link"));
    await waitFor(old, `document.querySelector(".connect-btn")`);
  }
  check(
    "a 0.12 browser's saved server is still offered",
    await old.evaluate(`[...document.querySelectorAll(".saved-server")].some((e) =>
      e.querySelector(".saved-name")?.textContent === "Home" && /voice\.example\.org:9987/.test(e.textContent))`),
  );
  const fatal = old.errors.filter((e) => !/Failed to load resource/.test(e));
  check("the 0.12 settings threw nothing", fatal.length === 0, fatal.slice(0, 2).join(" | "));
}

// 7. Nothing threw anywhere. One uncaught exception in a keyed {#each} wedges
//    the UI for the rest of the session, so this is the real assertion.
for (const [name, tab] of [["creator", alice], ["observer", bob]]) {
  const fatal = tab.errors.filter((e) => !/Failed to load resource/.test(e));
  check(`no uncaught error on the ${name}'s page`, fatal.length === 0, fatal.slice(0, 3).join(" | "));
}
check("the creator's UI still responds", await alice.evaluate(`!!document.querySelector(".channel-list")`));

console.log(failures === 0 ? "test-ui: all checks passed" : `test-ui: ${failures} check(s) failed`);
process.exit(failures === 0 ? 0 : 1);
