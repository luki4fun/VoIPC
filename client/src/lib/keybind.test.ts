// The key-capture rules, which two screens now share (Settings and the
// first-run audio setup). Worth pinning because the interesting half is the
// one nobody tries by hand: binding a bare modifier, and binding something
// that also mutes you.

import { test } from "node:test";
import assert from "node:assert/strict";
import { KeyCapture, formatBinding, shadows } from "./keybind.ts";

/** Enough of a KeyboardEvent for these rules. */
function ev(key: string, code: string, mods: Partial<Record<"ctrl" | "alt" | "shift", boolean>> = {}) {
  return {
    key,
    code,
    ctrlKey: !!mods.ctrl,
    altKey: !!mods.alt,
    shiftKey: !!mods.shift,
  } as KeyboardEvent;
}

test("a binding names the physical key, with its modifiers in a fixed order", () => {
  assert.equal(formatBinding(ev("v", "KeyV")), "KeyV");
  assert.equal(formatBinding(ev(" ", "Space", { ctrl: true })), "Ctrl+Space");
  // Always Ctrl, Alt, Shift — whatever order they were pressed in
  assert.equal(
    formatBinding(ev("V", "KeyV", { shift: true, ctrl: true, alt: true })),
    "Ctrl+Alt+Shift+KeyV",
  );
});

test("a normal key commits on the way down", () => {
  const c = new KeyCapture();
  assert.deepEqual(c.keydown(ev(" ", "Space")), { kind: "binding", binding: "Space" });
});

test("a lone modifier commits on the way up", () => {
  // The case that exists for push-to-talk: "my key is right Ctrl". It cannot
  // commit on keydown, because the user may still be reaching for a letter.
  const c = new KeyCapture();
  const held = c.keydown(ev("Control", "ControlRight", { ctrl: true }));
  assert.deepEqual(held, { kind: "hint", hint: "Ctrl+..." });
  assert.deepEqual(c.keyup(ev("Control", "ControlRight")), {
    kind: "binding",
    binding: "ControlRight",
  });
});

test("a modifier on the way to a real key does not commit by itself", () => {
  const c = new KeyCapture();
  c.keydown(ev("Control", "ControlLeft", { ctrl: true }));
  assert.deepEqual(c.keydown(ev("v", "KeyV", { ctrl: true })), {
    kind: "binding",
    binding: "Ctrl+KeyV",
  });
  // Releasing the Ctrl afterwards must not bind Ctrl over the top of it
  assert.equal(c.keyup(ev("Control", "ControlLeft")), null);
});

test("a push-to-talk key that also mutes you is named before it is chosen", () => {
  assert.equal(shadows("Ctrl+KeyM"), "mute");
  assert.equal(shadows("Ctrl+KeyD"), "deafen");
  assert.equal(shadows("Ctrl+Shift+KeyM"), "mute");
  // Without the Ctrl they are ordinary keys
  assert.equal(shadows("KeyM"), null);
  assert.equal(shadows("Space"), null);
  assert.equal(shadows("Alt+KeyD"), null);
});

test("a talk key people type with is told apart from one they do not", async () => {
  const { typedWith } = await import("./keybind.ts");
  for (const key of ["Space", "KeyV", "Digit4", "Comma", "Shift+KeyV"]) assert.ok(typedWith(key), key);
  for (const key of ["ControlRight", "F8", "CapsLock", "Ctrl+Space", "Alt+KeyV"]) assert.ok(!typedWith(key), key);
});

test("a key reads as it is printed", async () => {
  const { keyLabel } = await import("./keybind.ts");
  assert.equal(keyLabel("ControlRight"), "Right Ctrl");
  assert.equal(keyLabel("ShiftLeft"), "Left Shift");
  assert.equal(keyLabel("Ctrl+Shift+KeyM"), "Ctrl+Shift+M");
  assert.equal(keyLabel("Digit4"), "4");
  assert.equal(keyLabel("Space"), "Space");
  assert.equal(keyLabel("F8"), "F8");
});

test("a field being typed in owns every key", async () => {
  const { keyOwner } = await import("./keybind.ts");
  assert.equal(keyOwner({ tagName: "INPUT", type: "text" }), "text");
  assert.equal(keyOwner({ tagName: "INPUT" }), "text");
  assert.equal(keyOwner({ tagName: "TEXTAREA" }), "text");
  assert.equal(keyOwner({ tagName: "DIV", isContentEditable: true }), "text");
});

test("a slider is not a text field: push-to-talk survives dragging the mic gain", async () => {
  const { keyOwner } = await import("./keybind.ts");
  const mouseFocused = { tagName: "INPUT", type: "range", matches: () => false };
  assert.equal(keyOwner(mouseFocused), "none");
});

test("a control reached by keyboard keeps Space; one a click left focused does not", async () => {
  const { keyOwner } = await import("./keybind.ts");
  const button = (keyboard: boolean) => ({ tagName: "BUTTON", matches: (s: string) => s === ":focus-visible" && keyboard });
  assert.equal(keyOwner(button(true)), "control");
  assert.equal(keyOwner(button(false)), "none");
  const row = { tagName: "DIV", getAttribute: (n: string) => (n === "role" ? "button" : null), matches: () => true };
  assert.equal(keyOwner(row), "control");
  assert.equal(keyOwner({ tagName: "DIV", matches: () => true }), "none");
  assert.equal(keyOwner(null), "none");
});

test("Escape cancels a capture and Tab passes through; with a modifier both still bind", () => {
  const c = new KeyCapture();
  assert.deepEqual(c.keydown(ev("Escape", "Escape") as never), { kind: "cancel" });
  assert.deepEqual(c.keydown(ev("Tab", "Tab") as never), { kind: "pass" });
  assert.deepEqual(c.keydown(ev("Tab", "Tab", { shift: true }) as never), { kind: "pass" });
  const d = new KeyCapture();
  assert.deepEqual(d.keydown(ev("Escape", "Escape", { ctrl: true }) as never), { kind: "binding", binding: "Ctrl+Escape" });
});

// Ctrl+M and Ctrl+D (rc.8, DAY-3 and NAT-3): they did nothing while the cursor was in the message
// box, and a held key flipped the mute again at each repeat.

/** A press of `code`, as the window's key handler gets it. */
function press(code: string, more: Partial<KeyboardEvent> & { altGraph?: boolean } = {}) {
  const { altGraph, ...rest } = more;
  return {
    code, key: "", ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, repeat: false,
    getModifierState: (n: string) => n === "AltGraph" && !!altGraph,
    ...rest,
  } as KeyboardEvent;
}
const none = { talk: null, mute: "", deafen: "" };

test("Ctrl+M mutes and Ctrl+D deafens wherever the cursor is", async () => {
  const { shortcutOf } = await import("./keybind.ts");
  for (const owner of ["none", "control", "text"] as const) {
    assert.equal(shortcutOf(press("KeyM", { ctrlKey: true }), owner, none), "mute", owner);
    assert.equal(shortcutOf(press("KeyD", { metaKey: true }), owner, none), "deafen", owner);
    assert.equal(shortcutOf(press("KeyM"), owner, none), null, "a plain letter");
  }
});

test("a held key does nothing more, and stays ours", async () => {
  const { shortcutOf } = await import("./keybind.ts");
  assert.equal(shortcutOf(press("KeyM", { ctrlKey: true, repeat: true }), "text", none), "held");
  assert.equal(shortcutOf(press("KeyM", { repeat: true }), "text", none), null);
});

test("AltGr types: AltGr+M is a letter, not a mute", async () => {
  const { shortcutOf } = await import("./keybind.ts");
  // Windows says Ctrl+Alt for AltGr; a browser that says AltGraph alone means the same key
  assert.equal(shortcutOf(press("KeyM", { ctrlKey: true, altKey: true }), "text", none), null);
  assert.equal(shortcutOf(press("KeyM", { ctrlKey: true, altGraph: true }), "none", none), null);
});

test("the talk key wins over the shortcut it is", async () => {
  const { shortcutOf } = await import("./keybind.ts");
  assert.equal(shortcutOf(press("KeyM", { ctrlKey: true }), "none", { ...none, talk: "Ctrl+KeyM" }), null);
  assert.equal(shortcutOf(press("KeyD", { ctrlKey: true }), "none", { ...none, talk: "Ctrl+KeyM" }), "deafen");
});

test("on a Mac, Ctrl+D in a text field is the field's", async () => {
  const { shortcutOf } = await import("./keybind.ts");
  assert.equal(shortcutOf(press("KeyD", { ctrlKey: true }), "text", none, true), null);
  assert.equal(shortcutOf(press("KeyD", { metaKey: true }), "text", none, true), "deafen");
  assert.equal(shortcutOf(press("KeyD", { ctrlKey: true }), "none", none, true), "deafen");
});

test("the keys chosen in Settings work in the window too, but take nothing that types", async () => {
  const { shortcutOf } = await import("./keybind.ts");
  const keys = { talk: null, mute: "F9", deafen: "KeyN" };
  assert.equal(shortcutOf(press("F9"), "text", keys), "mute");
  assert.equal(shortcutOf(press("KeyN"), "none", keys), "deafen");
  assert.equal(shortcutOf(press("KeyN"), "text", keys), null, "a letter in a text field");
  assert.equal(shortcutOf(press("KeyN", { ctrlKey: true }), "text", keys), null, "nor with a Ctrl it does not name");
  const chord = { ...none, mute: "Ctrl+Shift+KeyK" };
  assert.equal(shortcutOf(press("KeyK", { ctrlKey: true, shiftKey: true }), "text", chord), "mute");
  assert.equal(shortcutOf(press("KeyK", { ctrlKey: true }), "text", chord), null);
  // Space and Enter on a button the keyboard moved to press that button
  assert.equal(shortcutOf(press("Space"), "control", { ...none, mute: "Space" }), null);
  assert.equal(shortcutOf(press("Space"), "none", { ...none, mute: "Space" }), "mute");
});

test("one press that the window and the system-wide keys both hear toggles once", async () => {
  const { onePress } = await import("./keybind.ts");
  const isNew = onePress();
  assert.equal(isNew("mute", 1000), true);
  assert.equal(isNew("mute", 1012), false, "the same press, from the other side");
  assert.equal(isNew("deafen", 1013), true, "another key");
  assert.equal(isNew("mute", 1260), true, "the next press");
});
