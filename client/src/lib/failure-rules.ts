// What went wrong, as a code to decide by and words a person understands: one table from the
// app's and the relay's own texts to both.
//
// A failure reaches the page as text: a Tauri command, the browser's backend and the relay all
// answer with a sentence, and a relay older than the app always will. So the sentences are looked
// for here and nowhere else, and failure-rules.test.ts checks that each still stands in the source
// that says it: reworded there, the test names it. A text no row knows is shown as it is.

export type FailureCode =
  // Signing in
  | "name_taken"
  | "version"
  | "needs_account"
  | "name_is_account"
  | "no_accounts"
  | "not_remembered"
  | "other_connection"
  | "sign_in_ended"
  | "use_password"
  | "reset_done"
  | "relay_id_clash"
  | "wrong_password"
  | "signed_in_elsewhere"
  | "banned"
  | "server_full"
  // The way to the server
  | "pin_changed"
  | "own_certificate"
  | "bad_certificate"
  | "was_public"
  | "no_address"
  | "udp_blocked"
  | "no_answer"
  // Afterwards
  | "not_connected"
  | "server_stopped"
  | "gone"
  | "cancelled"
  // The microphone
  | "mic_refused"
  | "other";

export interface Failure {
  code: FailureCode;
  /** What to show. */
  text: string;
  /** What was said, for the log and a "Details" fold. The same as `text` where that needs no
   *  other words. */
  raw: string;
}

export interface FailureRule {
  code: FailureCode;
  /** A piece of the text as its source writes it. */
  has: string;
  /** Plain words instead. Left out: the text is plain already. `raw` is the whole text. */
  says?: string | ((raw: string) => string);
  /** The words stand for the whole text. Otherwise only for it from `has` on, so that "Could not
   *  join #lobby: " stays in front of the reason. */
  whole?: boolean;
}

const found = (raw: string, at: RegExp) => raw.match(at)?.[1];
const noAddress = (raw: string) => {
  const host = found(raw, /(?:resolve(?: the edge)?|resolving(?: the edge)?|found for) ([^\s:]+)/);
  return `No server found at ${host ? `"${host}"` : "this address"}. Check the spelling and your internet connection.`;
};
const noAnswer = (raw: string) => {
  const place = found(raw, /(?:connect(?:ing)? to(?: the edge)?|reach(?: https?:\/\/)?) ?(?:https?:\/\/)?(\S*[^\s:,.(])/);
  return `${place ?? "The server"} does not answer. Is the server running, and are the address and the port right?`;
};
const UDP_BLOCKED =
  "Your network does not let VoIPC through to this server (it blocks UDP). Try another network, or ask whoever runs the server to turn on its TCP fallback.";
const NOT_CONNECTED = "You are not connected right now.";

/** In order: the first row whose piece stands in the text decides. */
export const FAILURE_RULES: readonly FailureRule[] = [
  { code: "version", has: "version mismatch" },
  { code: "name_taken", has: "username already taken", says: "Somebody there already uses this name.", whole: true },
  { code: "needs_account", has: "needs an account" },
  { code: "use_password", has: "Sign in with your password: " },
  { code: "name_is_account", has: "belongs to an account here" },
  { code: "no_accounts", has: "this server has no accounts", says: "This server has no accounts. Come as a guest.", whole: true },
  { code: "not_remembered", has: "not remembered on this server" },
  { code: "not_remembered", has: "not remembered here any more" },
  { code: "not_remembered", has: "device's key is damaged" },
  // l4f-accounts' own answer (its BAD_DEVICE), which the relay passes on: a key unused too long,
  // or an account that was disabled
  {
    code: "not_remembered",
    has: "is not remembered any more",
    says: "This device is not remembered on this server any more. Sign in with your password.",
    whole: true,
  },
  { code: "other_connection", has: "was not made on this connection" },
  { code: "sign_in_ended", has: "That sign-in has ended." },
  { code: "reset_done", has: "Your password was reset." },
  { code: "relay_id_clash", has: "forget its account id" },
  // l4f-accounts' answer to a name or a password it does not know
  { code: "wrong_password", has: "Wrong username or password" },
  // Both to the device shown out and to one that came back by itself. A second browser tab is
  // one as well, which read as if somebody had the password
  {
    code: "signed_in_elsewhere",
    has: "signed in on another device",
    says: "You signed in somewhere else (another device or another browser tab).",
    whole: true,
  },
  { code: "banned", has: "banned from this server" },
  { code: "server_full", has: "server is full", says: "This server is full right now. Try again later.", whole: true },

  { code: "pin_changed", has: "fingerprint changed" },
  // Signed by somebody everybody trusts, and still no good: nothing to trust by hand
  {
    code: "bad_certificate",
    has: "certificate expired",
    says: "This server's certificate has run out, so VoIPC cannot check that it is the right server. Tell whoever runs it: it has to be renewed.",
    whole: true,
  },
  {
    code: "bad_certificate",
    has: "certificate not valid yet",
    says: "This server's certificate is not valid yet by this device's clock. Check the date and time here.",
    whole: true,
  },
  {
    code: "bad_certificate",
    has: "certificate not valid for name",
    says: "This server's certificate is for another address than the one you typed. Use the address its people gave you, by name and not by number.",
    whole: true,
  },
  {
    code: "was_public",
    has: "This device knows the server by a public certificate",
    says:
      "This server has shown a public certificate before, and now it shows one of its own. " +
      "Somebody may be between you and it. Ask whoever runs the server before you go on. " +
      'If they changed it, use "Forget pinned certificate" when you connect.',
    whole: true,
  },
  {
    code: "own_certificate",
    has: "invalid peer certificate",
    says: "This server uses its own certificate, so VoIPC cannot check by itself that it is the right server.",
    whole: true,
  },
  { code: "no_address", has: "Could not resolve", says: noAddress, whole: true },
  { code: "no_address", has: "Timed out resolving", says: noAddress, whole: true },
  { code: "no_address", has: "No addresses found for", says: noAddress, whole: true },
  // Only where the server did answer over TCP: no answer on either way says nothing about UDP
  { code: "udp_blocked", has: "this server has no TCP fallback", says: UDP_BLOCKED, whole: true },
  { code: "udp_blocked", has: "The server answered on TCP, so UDP port", says: UDP_BLOCKED, whole: true },
  { code: "no_answer", has: "Timed out connecting to", says: noAnswer, whole: true },
  { code: "no_answer", has: "Could not connect to", says: noAnswer, whole: true },
  // The browser: a certificate it does not trust fails like a server that is off
  {
    code: "no_answer",
    has: "is the server's certificate trusted by this browser?",
    says: (raw) => `${noAnswer(raw)} If it has a certificate of its own, open its address in this browser once and accept it.`,
    whole: true,
  },
  { code: "no_answer", has: "Timed out in WebTransport handshake", says: noAnswer, whole: true },

  { code: "server_stopped", has: "server shutting down", says: "The server was stopped or is restarting.", whole: true },
  { code: "server_stopped", has: "updating to VoIPC", says: "The server is updating and will be back in a moment.", whole: true },
  { code: "not_connected", has: "Not connected to", says: NOT_CONNECTED },
  { code: "not_connected", has: "Signal not initialized", says: NOT_CONNECTED },
  { code: "not_connected", has: "E2E encryption not initialized", says: NOT_CONNECTED },
  { code: "not_connected", has: "TCP send channel closed", says: NOT_CONNECTED },
  { code: "gone", has: "channel does not exist", says: "That channel is gone." },
  { code: "cancelled", has: "Sign-in cancelled." },
  // The share's picker was closed: nothing to say (ScreenShareSourcePicker.svelte)
  { code: "cancelled", has: "Screen choice cancelled." },

  { code: "mic_refused", has: "is blocking the microphone" },
  {
    code: "mic_refused",
    has: "Microphone access denied",
    says: "This browser blocks the microphone for this page. Allow it at the left of the address bar, then try again.",
    whole: true,
  },
];

/** What a failure is and how to say it. Takes what a `catch` gets: a text or an `Error`. */
export function failureOf(e: unknown): Failure {
  const raw = (e instanceof Error ? e.message : String(e)).replace(/(^|: )Error: /g, "$1");
  // A server before 1.18.0-rc.8 names a voice room that is gone by its number
  const said = raw.replace(/channel \d+ does not exist/, "channel does not exist");
  for (const rule of FAILURE_RULES) {
    const at = said.indexOf(rule.has);
    if (at < 0) continue;
    if (rule.says === undefined) return { code: rule.code, text: raw, raw };
    const words = typeof rule.says === "function" ? rule.says(raw) : rule.says;
    const before = rule.whole ? "" : raw.slice(0, at);
    return { code: rule.code, text: before ? before + words[0].toLowerCase() + words.slice(1) : words, raw };
  }
  return { code: "other", text: raw, raw };
}

/** Whether a server shows another certificate than this device knows it by: the way on, once its
 *  people say that they changed it, is to forget the old one. */
export const pinRejected = (code: FailureCode): boolean => code === "pin_changed" || code === "was_public";

/** The certificate this device knew and the one shown now, where the refusal names both
 *  (transport.rs). */
export function certificatesIn(raw: string): { known: string; offered: string } | null {
  const m = raw.match(/remembered (?:SHA-256 )?([0-9A-F:]+|a public certificate); offered SHA-256 ([0-9A-F:]+)/);
  return m && { known: m[1], offered: m[2] };
}
