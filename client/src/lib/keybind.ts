// Capturing a key binding, and knowing when one collides with something else.
//
// Lifted out of SettingsPanel so the first-run audio setup can ask for a
// push-to-talk key with the same behaviour rather than a second, slightly
// different one — and so the rules below can be tested without a browser.
//
// The shape a caller uses is: hand every keydown and keyup to a `KeyCapture`
// while it is open, and act on whatever it hands back.

/** What a capture wants the UI to do after one event. */
export type CaptureStep =
  /** Nothing yet; show `hint` ("Ctrl+Alt+…") so the user sees it listening. */
  | { kind: "hint"; hint: string }
  /** Done: this is the binding. */
  | { kind: "binding"; binding: string }
  /** Escape: stop listening, keep the old binding. */
  | { kind: "cancel" }
  /** Tab: not a binding — let it move the focus on (which ends the capture). */
  | { kind: "pass" };

const MODIFIER_KEYS = ["Control", "Shift", "Alt", "Meta"];

/**
 * A binding string as the rest of the app spells it: modifiers in a fixed
 * order, then the physical key code — `"Ctrl+Space"`, `"KeyV"`, `"ShiftLeft"`.
 *
 * `e.code`, not `e.key`: the binding has to survive a keyboard layout change,
 * and the global hook on the Rust side matches physical keys too.
 */
export function formatBinding(e: KeyboardEvent): string {
  const parts: string[] = [];
  if (e.ctrlKey) parts.push("Ctrl");
  if (e.altKey) parts.push("Alt");
  if (e.shiftKey) parts.push("Shift");
  parts.push(e.code);
  return parts.join("+");
}

/** A binding string as its parts: the modifiers it names and its key's `e.code`. */
export function parseBinding(binding: string): { ctrl: boolean; alt: boolean; shift: boolean; code: string } {
  const parts = binding.split("+");
  return {
    ctrl: parts.includes("Ctrl"),
    alt: parts.includes("Alt"),
    shift: parts.includes("Shift"),
    code: parts[parts.length - 1],
  };
}

/** Is this press the whole binding: its key, while every modifier it names is held? */
export function matchesBinding(e: KeyboardEvent, binding: string): boolean {
  const { ctrl, alt, shift, code } = parseBinding(binding);
  return e.code === code && (!ctrl || e.ctrlKey) && (!alt || e.altKey) && (!shift || e.shiftKey);
}

/**
 * One key-capture session.
 *
 * Two ways to finish, and both are wanted: a normal key ends it on keydown
 * with whatever modifiers were held, and a *lone* modifier ends it on keyup —
 * which is how "push-to-talk is my right Ctrl" gets bound at all. A modifier
 * pressed on the way to a normal key must not commit, hence `sawKey`.
 */
export class KeyCapture {
  private sawKey = false;

  /** The prompt to show before anything has been pressed. */
  static readonly PROMPT = "Press any key or combo...";

  keydown(e: KeyboardEvent): CaptureStep {
    // Escape and Tab are how a keyboard gets out of the field. Bound, they
    // trapped it there: Escape became push-to-talk instead of cancelling, and
    // Tab could never leave. With a modifier held they are still bindable.
    const bare = !e.ctrlKey && !e.altKey && !e.metaKey;
    if (bare && !e.shiftKey && e.key === "Escape") return { kind: "cancel" };
    if (bare && e.key === "Tab") return { kind: "pass" };
    if (MODIFIER_KEYS.includes(e.key)) {
      // `e.ctrlKey` is already true for the modifier being pressed in most
      // browsers, but not all, so the key itself is checked as well.
      const parts: string[] = [];
      if (e.ctrlKey || e.key === "Control") parts.push("Ctrl");
      if (e.altKey || e.key === "Alt") parts.push("Alt");
      if (e.shiftKey || e.key === "Shift") parts.push("Shift");
      return { kind: "hint", hint: parts.join("+") + "+..." };
    }
    this.sawKey = true;
    return { kind: "binding", binding: formatBinding(e) };
  }

  /** `null` while the capture is still waiting for something bindable. */
  keyup(e: KeyboardEvent): { kind: "binding"; binding: string } | null {
    if (MODIFIER_KEYS.includes(e.key) && !this.sawKey) {
      return { kind: "binding", binding: e.code };
    }
    return null;
  }
}

/**
 * Does this binding also trigger one of the app's fixed shortcuts?
 *
 * Ctrl+M mutes and Ctrl+D deafens, wherever the focus is. Binding push-to-talk
 * to one of them used to open the microphone and mute it with the same press,
 * which is the sort of thing somebody discovers mid-sentence. VoiceControls
 * now lets the push-to-talk key win, so this is a warning rather than a
 * refusal — but it should be said before it is chosen, not discovered.
 */
export function shadows(binding: string): "mute" | "deafen" | null {
  const parts = binding.split("+");
  const code = parts[parts.length - 1];
  const withCtrl = parts.includes("Ctrl");
  if (!withCtrl) return null;
  if (code === "KeyM") return "mute";
  if (code === "KeyD") return "deafen";
  return null;
}

/**
 * Is this talk key one that people type with? The desktop app hears it in every program without
 * taking it from them, so each space written in a chat elsewhere opened the microphone. A key
 * held with Ctrl or Alt types nothing.
 */
export function typedWith(binding: string): boolean {
  const parts = binding.split("+");
  if (parts.includes("Ctrl") || parts.includes("Alt")) return false;
  return /^(Space|Key[A-Z]|Digit\d|Backquote|Minus|Equal|Bracket(Left|Right)|Backslash|Semicolon|Quote|Comma|Period|Slash)$/.test(
    parts[parts.length - 1],
  );
}

export const TYPED_WITH_HINT =
  "You also type with this key: it opens your microphone in other programs too, each time you type it.";

/** A binding as a person reads it: "Right Ctrl", "Ctrl+M". */
export function keyLabel(binding: string): string {
  return binding
    .split("+")
    .map((part) => {
      const side = /^(Control|Shift|Alt)(Left|Right)$/.exec(part);
      if (side) return `${side[2]} ${side[1] === "Control" ? "Ctrl" : side[1]}`;
      return part.replace(/^(?:Key|Digit)(?=.$)/, "");
    })
    .join("+");
}

/** The part of an element `keyOwner` reads; a real element has all of it. */
export interface KeyTarget {
  tagName: string;
  type?: string;
  isContentEditable?: boolean;
  getAttribute?(name: string): string | null;
  matches?(selector: string): boolean;
}

/** Inputs that take a key for themselves rather than typing it. */
const CONTROL_INPUTS = new Set(["range", "checkbox", "radio", "color", "button", "submit", "reset", "file"]);
const CONTROL_ROLES = new Set(["button", "menuitem", "tab", "checkbox", "switch", "option", "radio"]);

/**
 * Who a key pressed on `target` belongs to, before the window-level shortcuts
 * see it (VoiceKeys):
 *
 * - `"text"`: a field being typed in. Every key is the field's.
 * - `"control"`: a button, select, checkbox, slider… that the keyboard moved
 *   to (`:focus-visible`). Space and Enter are its, so it can be pressed.
 * - `"none"`: anything else, including a control a mouse click left focused —
 *   a click leaves focus on the button it pressed, and push-to-talk on Space
 *   must not stop working because the last click was the mute button.
 *
 * A slider or checkbox used to count as a text field (it is an INPUT), so
 * after dragging the mic gain push-to-talk did nothing until a click elsewhere.
 */
export function keyOwner(target: KeyTarget | null): "text" | "control" | "none" {
  if (!target) return "none";
  const tag = target.tagName;
  if (target.isContentEditable || tag === "TEXTAREA") return "text";
  if (tag === "INPUT" && !CONTROL_INPUTS.has((target.type ?? "text").toLowerCase())) return "text";
  const role = target.getAttribute?.("role") ?? "";
  const control =
    tag === "INPUT" || tag === "BUTTON" || tag === "SELECT" || tag === "SUMMARY" ||
    (tag === "A" && !!target.getAttribute?.("href")) || CONTROL_ROLES.has(role);
  if (!control) return "none";
  let keyboard = false;
  try {
    keyboard = target.matches?.(":focus-visible") ?? false;
  } catch {
    // An engine without :focus-visible: treat focus as the mouse's
  }
  return keyboard ? "control" : "none";
}

/** The keys `shortcutOf` knows besides Ctrl+M and Ctrl+D: the talk key while there is one, and the
 *  mute and deafen keys chosen in Settings ("" for none). */
export interface ShortcutKeys {
  talk: string | null;
  mute: string;
  deafen: string;
}

/**
 * The mute or deafen key this press is, wherever the cursor is, or null. `"held"` is the repeat
 * of one: it toggles nothing, but it is not the browser's either.
 *
 * The chosen keys are here too, because on Windows the system-wide hook hears nothing while this
 * window is in front. Where both hear a press, `onePress` makes it one.
 *
 * In a text field only what types nothing counts: Ctrl with a key, or an F key. With Alt it may
 * type, since Windows reports AltGr as Ctrl+Alt (AltGr+M is µ on a German keyboard). On a Mac
 * Ctrl+D edits the text, so there it takes Cmd.
 */
export function shortcutOf(
  e: KeyboardEvent,
  owner: "text" | "control" | "none",
  keys: ShortcutKeys,
  mac = false,
): "mute" | "deafen" | "held" | null {
  if (keys.talk && matchesBinding(e, keys.talk)) return null;
  if (pressesControl(e, owner)) return null;
  const text = owner === "text";
  const alt = e.altKey || !!e.getModifierState?.("AltGraph");
  const ctrl = !alt && (e.metaKey || (e.ctrlKey && !(text && mac)));
  const chosen = (binding: string) => {
    if (!binding || !matchesBinding(e, binding)) return false;
    const { ctrl: withCtrl, code } = parseBinding(binding);
    return !text || (!alt && (withCtrl || /^F\d+$/.test(code)));
  };
  const which =
    (ctrl && e.code === "KeyM") || chosen(keys.mute)
      ? "mute"
      : (ctrl && e.code === "KeyD") || chosen(keys.deafen)
        ? "deafen"
        : null;
  return which && e.repeat ? "held" : which;
}

/** Space and Enter press the control the keyboard moved to (`keyOwner`). */
export function pressesControl(e: KeyboardEvent, owner: "text" | "control" | "none"): boolean {
  return owner === "control" && (e.code === "Space" || e.key === "Enter");
}

/** How far apart the window and the system-wide keys can hear the same press. */
const ONE_PRESS_MS = 250;

/** Whether a toggle by key is a new press or the one just heard from the other side: Linux hears
 *  a key in the window and system-wide, and the second toggle undid the first. */
export function onePress(): (which: "mute" | "deafen", now: number) => boolean {
  const last = { mute: -Infinity, deafen: -Infinity };
  return (which, now) => {
    if (now - last[which] < ONE_PRESS_MS) return false;
    last[which] = now;
    return true;
  };
}
