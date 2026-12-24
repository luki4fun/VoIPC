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
  | "not_remembered"
  | "use_password"
  | "reset_done"
  | "relay_id_clash"
  | "banned"
  | "server_full"
  // The way to the server
  | "pin_changed"
  | "own_certificate"
  | "no_address"
  | "udp_blocked"
  | "no_answer"
  // Afterwards
  | "not_connected"
  | "gone"
  | "cancelled"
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
  { code: "not_remembered", has: "not remembered on this server" },
  { code: "not_remembered", has: "device's key is damaged" },
  { code: "reset_done", has: "Your password was reset." },
  { code: "relay_id_clash", has: "forget its account id" },
  { code: "banned", has: "banned from this server" },
  { code: "server_full", has: "server is full", says: "This server is full right now. Try again later.", whole: true },

  { code: "pin_changed", has: "fingerprint changed" },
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

  { code: "not_connected", has: "Not connected to", says: NOT_CONNECTED },
  { code: "not_connected", has: "Signal not initialized", says: NOT_CONNECTED },
  { code: "not_connected", has: "E2E encryption not initialized", says: NOT_CONNECTED },
  { code: "not_connected", has: "TCP send channel closed", says: NOT_CONNECTED },
  { code: "gone", has: "channel does not exist", says: "That channel is gone." },
  { code: "cancelled", has: "Sign-in cancelled." },
];

/** What a failure is and how to say it. Takes what a `catch` gets: a text or an `Error`. */
export function failureOf(e: unknown): Failure {
  const raw = (e instanceof Error ? e.message : String(e)).replace(/(^|: )Error: /g, "$1");
  for (const rule of FAILURE_RULES) {
    const at = raw.indexOf(rule.has);
    if (at < 0) continue;
    if (rule.says === undefined) return { code: rule.code, text: raw, raw };
    const words = typeof rule.says === "function" ? rule.says(raw) : rule.says;
    const before = rule.whole ? "" : raw.slice(0, at);
    return { code: rule.code, text: before ? before + words[0].toLowerCase() + words.slice(1) : words, raw };
  }
  return { code: "other", text: raw, raw };
}
