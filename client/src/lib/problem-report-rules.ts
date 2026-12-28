// The problem report's rules: the one redaction a report goes through before anyone sees it
// (`redact`), and the GitHub issue page it is attached to (`issueUrl`), which the performance
// check's result uses too. Pure, so problem-report-rules.test.ts runs them under Node.
//
// A report holds the app's log, and the log names servers, people and channels. They are
// blanked here, once: in the parts that can carry them (the logs and the person's own words) the
// names this device knows become stable placeholders (`server-1`, `user-2`, `channel-3`), so a
// report still says "user-2 joined, then user-2's camera froze"; everywhere the shapes of
// addresses, host names, e-mails, home folders, long hex runs and the log's name fields are
// blanked whatever they hold.

/** A thing whose names are blanked, with every spelling of it: a server's host, its
 *  `host:port` and its bookmark's name; a person's name with and without its tag. */
export interface KnownThing {
  kind: "server" | "user" | "channel";
  values: string[];
}

/** Values shorter than this are left alone: a one-letter name would blank every "a". Not so in a
 *  script written without spaces, where one letter can be a whole name. */
const MIN_KNOWN = 2;
/** The app's own name is never a name to blank, whoever calls a server or a channel that:
 *  `voipc-client.exe` and "VoIPC" are the report's own words. */
const APP_NAME = "voipc";

const WORD = /[\p{L}\p{N}_]/u;
const isWord = (ch: string | undefined) => ch !== undefined && WORD.test(ch);
/** Scripts that put no space between words: a name there stands right against the next word
 *  (`田中さんの声`), so nothing marks where it ends. */
const UNSPACED = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}\p{Script=Thai}\p{Script=Lao}\p{Script=Khmer}\p{Script=Myanmar}]/u;
const isUnspaced = (ch: string | undefined) => ch !== undefined && UNSPACED.test(ch);

interface KnownEntry {
  value: string;
  /** Servers' hosts are case-blind (`Example.org` is `example.org`); names are as written. */
  fold: boolean;
  placeholder: string;
}

/** The placeholders, numbered per kind in the order the things come; the first thing that
 *  names a value keeps it. `Anna` and `anna` are two people's names, so each has its own. */
function knownEntries(known: KnownThing[], anyCase: boolean): KnownEntry[] {
  const counts = { server: 0, user: 0, channel: 0 };
  const seen = new Set<string>();
  const seenAnyCase = new Set<string>();
  const out: KnownEntry[] = [];
  for (const thing of known) {
    const fold = anyCase || thing.kind === "server";
    const values = [...new Set(thing.values.map((v) => v.trim()))].filter(
      (v) => (v.length >= MIN_KNOWN || isUnspaced(v[0])) && v.toLowerCase() !== APP_NAME && !seen.has(v) && !seenAnyCase.has(v.toLowerCase()),
    );
    if (values.length === 0) continue;
    const placeholder = `${thing.kind}-${++counts[thing.kind]}`;
    for (const value of values) {
      seen.add(value);
      if (fold) seenAnyCase.add(value.toLowerCase());
      out.push({ value, fold, placeholder });
    }
  }
  return out;
}

/** Every known value that stands as a whole word (no letter, digit or `_` right before or
 *  after it, in a script that has spaces), longest first, becomes its placeholder. One pass: at each word's start, one look
 *  per length a known value starting with those two letters has, so a big roster (where many
 *  names start alike) does not make it slow. */
function replaceKnown(text: string, known: KnownThing[], anyCase: boolean): string {
  const exact = new Map<string, string>();
  const folded = new Map<string, string>();
  const lengths = new Map<string, number[]>();
  for (const e of knownEntries(known, anyCase)) {
    if (e.fold) folded.set(e.value.toLowerCase(), e.placeholder);
    else exact.set(e.value, e.placeholder);
    const key = e.value.slice(0, 2).toLowerCase();
    const list = lengths.get(key) ?? [];
    if (!list.includes(e.value.length)) list.push(e.value.length);
    lengths.set(key, list);
  }
  if (lengths.size === 0) return text;
  for (const list of lengths.values()) list.sort((a, b) => b - a);

  let out = "";
  let copied = 0;
  for (let i = 0; i < text.length; ) {
    let hit: { len: number; placeholder: string } | null = null;
    if (!isWord(text[i - 1]) || isUnspaced(text[i])) {
      const here = lengths.get(text.slice(i, i + 2).toLowerCase()) ?? (isUnspaced(text[i]) ? lengths.get(text[i]) : undefined);
      for (const len of here ?? []) {
        if (isWord(text[i + len]) && !isUnspaced(text[i + len - 1])) continue;
        const here = text.slice(i, i + len);
        const placeholder = exact.get(here) ?? folded.get(here.toLowerCase());
        if (placeholder) {
          hit = { len, placeholder };
          break;
        }
      }
    }
    if (hit) {
      out += text.slice(copied, i) + hit.placeholder;
      i += hit.len;
      copied = i;
    } else {
      i++;
    }
  }
  return out + text.slice(copied);
}

/** A placeholder `replaceKnown` wrote: a field that holds one keeps it. */
const PLACEHOLDER = /^(?:server|user|channel)-\d+$/;

/** The log's name fields, as tracing writes them: `name="alice"`, `host=example.org`. A person's
 *  name without quotes can hold spaces (`account=Max Mustermann`): it goes on to the next field. */
const FIELD = /\b(account|name|username)=("[^"]*"|[^\s,;)\]}]+(?: +(?![\w.]+=)[^\s,;)\]}]+)*)|\b(host|hostname|server|addr|address|from|to)=(Some\("[^"]*"\)|"[^"]*"|[^\s,;)\]}]+)/g;
/** A sound device in a log line, up to its closing quote or the field after it (the voice
 *  engine's; windows.rs `WASAPI loopback`): only its owner's name goes (`deviceModel`). */
const DEVICE = /\bdevice=("[^"\n]*"|[^\n]*?(?=, rate=|$))/gm;
/** A string as Rust's Debug form prints it, escapes and all. */
const DEBUG_STR = String.raw`"(?:[^"\\]|\\.)*"`;
/** The same fields, and the ones that end in them (`from_username`, `channel_name`,
 *  `public_host`), as Rust's Debug form prints a whole message (`compat.rs` logs an unexpected
 *  one): `name: "alice"`, `name: Some("alice")`, `names: ["a", "b"]`. */
const DEBUG_FIELD = new RegExp(
  String.raw`\b((?:[a-z]+_)*(?:account|name|names|username|host|hostname|server|addr|address)): ` +
    String.raw`(Some\(${DEBUG_STR}\)|${DEBUG_STR}|\[(?:${DEBUG_STR}(?:, )?)*\])`,
  "g",
);

const URL_SHAPE = /\b[a-z][a-z0-9+.-]*:\/\/[^\s"'<>()\]]+/gi;
const EMAIL = /[\p{L}\p{N}._%+-]+@[\p{L}\p{N}-]+(?:\.[\p{L}\p{N}-]+)+/gu;
/** A home folder: the owner's name (with its spaces, where a separator says it ended) and what
 *  lies below it, up to a quote, a colon or the line's end. */
const WINDOWS_HOME = /([A-Za-z]:(?:\\\\|\\|\/)Users(?:\\\\|\\|\/))(?:[^\\/\n"'<>|:*?]+(?=[\\/])|[^\\/\s"'<>|:*?]+)([\\/][^"'<>|:*?\n]*)?/gi;
const UNIX_HOME = /(\/home\/|\/Users\/)[^/\s"'<>:]+(\/[^"'<>|:\n]*)?/g;
/** The app's own folders say where a file was looked for; any other folder or file name is the
 *  person's (`Music/Anna's birthday.wav`). */
const belowHome = (rest: string | undefined) => (!rest ? "" : /[\\/]\.?(?:com\.)?voipc/i.test(rest) ? rest : `${rest.match(/^[\\/]+/)?.[0]}<path>`);
/** An invite's code without its address: `#join=…`, `#channel=…`. */
const INVITE = /#(?:join|channel)=[^\s"'<>]+/g;
const IPV4 = /(?<![\w.])(\d{1,3}(?:\.\d{1,3}){3})(?![\w]|\.\d)/g;
/** A dotted quad that is a version: `Chrome/131.0.0.0`, `version 1.17.0.0`. */
const VERSION_BEFORE = /(?:\/|\b(?:version|ver|v|build)[\s:=]*)$/i;
const IPV6 = /(?<![\w:.])(?:[0-9a-f]{0,4}:){2,7}(?:\d{1,3}(?:\.\d{1,3}){3}|[0-9a-f]{0,4})(?![\w:])/gi;
const HOST_PORT = /(?<![\w./\\-])((?:[a-z0-9-]+\.)+([a-z][a-z0-9-]*)):(\d{2,5})(?![\d]|:\d)/gi;
/** A host name by its shape: dotted labels, the last of 2-63 letters (`voip.example.org`,
 *  `relay.my-server.de`), wherever it stands. Versions and codec strings end in digits and stay
 *  (`1.17.0`, `Chrome/131.0.0.0`, `avc1.640033`); so does `e.g.`, whose last label is one
 *  letter. A wildcard certificate's name too (`*.example.org`). */
const HOST_NAME = /(?<![\w.@-])((?:\*\.)?(?:[a-z0-9_](?:[a-z0-9_-]{0,61}[a-z0-9_])?\.)+([a-z]{2,63}))(?![\w-]|\.[a-z0-9])/gi;
/** The extensions of the file names the app's own text carries: its program and libraries,
 *  drivers in a crash event, its log and settings, sources in a panic's place, pictures. A
 *  dotted name ending in one is a file, not a host (`voipc-client.exe`, `settings.json`,
 *  `lib.rs:86`), so it stays; a host under one of these (`.rs`, `.so` are countries too) is
 *  blanked only when the app knows it or it follows "resolve". One list, for both rules above. */
const FILE_EXTENSIONS = new Set([
  "exe", "dll", "sys", "so", "dylib", "pdb", "wasm",
  "log", "json", "txt", "toml", "yml", "yaml", "ini", "xml", "db", "lock",
  "rs", "ts", "js", "mjs", "svelte", "html", "css", "c", "cpp", "h", "hpp", "kt", "java",
  "png", "jpg", "jpeg", "gif", "webp", "svg", "ico",
]);
/** Dotted names that are no host and that a report needs: the desktop portals' D-Bus names
 *  (`org.freedesktop.portal.Camera`, a camera or a share that did not open on Linux) and the
 *  Android app's own package (`com.voipc.app`, in its paths). Reverse-DNS by shape, so the
 *  host rule would blank them; a host never starts with these. */
const NOT_A_HOST_NAME = /^(?:org\.freedesktop|org\.gnome|org\.kde|com\.voipc)\./i;
/** The word an address lookup names (transport.rs: `Could not resolve nas`, `Timed out
 *  resolving the edge voip.example.org`): a single-label host such as `nas` or `localhost` has
 *  no other shape to know it by. The word ends at a space or a colon. */
const RESOLVED = /\b(resolv(?:e|es|ed|ing)\s+(?:(?:the|a|an)\s+)?(?:(?:edge|host|hostname|address|server|relay)\s+)?)([^\s:]+)/gi;
/** Words after "resolve" that are no host: `Failed to resolve path`, `resolved to`. */
const NOT_A_HOST = new Set(["path", "to", "in", "by", "at", "from", "for", "with", "after", "within", "it", "this", "that", "and", "or", "of"]);
/** A one-label host with its port, after the word that says it is one (transport.rs: `Could not
 *  connect to nas:9987`, `fingerprint changed for nas:9987`). */
const NAMED_PORT = /\b(to|with|for|from|at|edge|reach|server) (?=[a-z0-9-]*[a-z])[a-z0-9][a-z0-9-]*:(\d{2,5})(?![\d:])/gi;
/** A placeholder this rule wrote: `<host>`, `<ip>`, `<url>`. */
const SHAPE_PLACEHOLDER = /^<[a-z]+>$/;
/** A run of 32 hex digits or more: a key, a hash, a nonce. No log line should carry one (the
 *  Signal library's are left out of the desktop's kept log), and none in a report says
 *  anything a reader needs. */
const HEX_RUN = /(?<![0-9a-f])[0-9a-f]{32,}(?![0-9a-f])/gi;
/** The same with colons, as a certificate's fingerprint is shown (transport.rs
 *  `fingerprint_text`): public scan data finds the server by it. */
const FINGERPRINT = /(?<![0-9a-f:])(?:[0-9a-f]{2}:){15,}[0-9a-f]{2}(?![0-9a-f:])/gi;

/**
 * The report's text with names and addresses blanked. Known values first (so they keep
 * stable placeholders), then whatever has the shape of an address, a host name, an e-mail, a
 * home folder, a long hex run or a name field. Version numbers, figures (`59.8 fps`,
 * `1920x1080`), codec names, file names, plain numbers and times stay.
 *
 * `anyCase`: names count however they are capitalised. For the person's own words; in the log a
 * name is as the app wrote it, and `max` anywhere would blank ordinary words.
 */
export function redact(text: string, known: KnownThing[], anyCase = false): string {
  let t = replaceKnown(text, known, anyCase);
  t = t.replace(URL_SHAPE, "<url>");
  t = t.replace(INVITE, "#<invite>");
  t = t.replace(EMAIL, "<email>");
  t = t.replace(WINDOWS_HOME, (_all, home: string, rest?: string) => `${home}<user>${belowHome(rest)}`);
  t = t.replace(UNIX_HOME, (_all, home: string, rest?: string) => `${home}<user>${belowHome(rest)}`);
  t = t.replace(DEVICE, (_all, name: string) => `device=${deviceModel(name)}`);
  t = t.replace(FIELD, (all, who?: string, name?: string, where?: string, place?: string) =>
    PLACEHOLDER.test((name ?? place ?? "").replace(/^Some\(|\)$/g, "").replace(/^"|"$/g, "")) ? all : `${who ?? where}=<blanked>`,
  );
  t = t.replace(DEBUG_FIELD, (all, key: string, value: string) =>
    PLACEHOLDER.test(value.replace(/^Some\(|\)$/g, "").replace(/^"|"$/g, "")) ? all : `${key}: <blanked>`,
  );
  t = t.replace(HEX_RUN, "<hex>").replace(FINGERPRINT, "<hex>");
  t = t.replace(IPV4, (all: string, ip: string, at: number, whole: string) => {
    const octets = ip.split(".").map(Number);
    if (octets.some((o) => o > 255)) return all;
    if (VERSION_BEFORE.test(whole.slice(Math.max(0, at - 12), at))) return all;
    return "<ip>";
  });
  t = t.replace(IPV6, (all: string) => {
    // A time (20:31:05) has two colons and no "::"; an address has "::" or six groups or more
    const colons = all.split(":").length - 1;
    return all.includes("::") || colons >= 5 ? "<ip>" : all;
  });
  t = t.replace(HOST_PORT, (all, _host: string, last: string, port: string) =>
    FILE_EXTENSIONS.has(last.toLowerCase()) ? all : `<host>:${port}`,
  );
  t = t.replace(NAMED_PORT, (all, lead: string, port: string) =>
    PLACEHOLDER.test(all.slice(lead.length + 1, -port.length - 1)) ? all : `${lead} <host>:${port}`,
  );
  t = t.replace(HOST_NAME, (all, name: string, last: string) =>
    FILE_EXTENSIONS.has(last.toLowerCase()) || NOT_A_HOST_NAME.test(name) ? all : "<host>",
  );
  t = t.replace(RESOLVED, (all, lead: string, word: string) => {
    const bare = word.replace(/^["'(\[]+|["')\],.;]+$/g, "");
    if (!bare || PLACEHOLDER.test(bare) || SHAPE_PLACEHOLDER.test(bare) || NOT_A_HOST.has(bare.toLowerCase())) return all;
    return lead + word.replace(bare, "<host>");
  });
  return t;
}

/** A device's name without its owner's: `Anna's AirPods` and `AirPods von Anna` name a person,
 *  and the model is what a report needs. */
export function deviceModel(name: string): string {
  return name
    .replace(/[\p{L}\p{N}._-]+(?: [\p{L}\p{N}._-]+)?['’]s? (?=\p{L})/gu, "<user>'s ")
    .replace(/\b(AirPods(?: Pro| Max)?|iPhone|iPad|Galaxy [\p{L}\p{N}]+|Buds|Pixel(?: [\p{L}\p{N}]+)?) (von|de|di|van|of|from) [^()";,\n]+/gu, "$1 $2 <user>");
}

// --- The report's parts ----------------------------------------------------------------------

/** A part of the report: its title, its lines, and whether it is text that can name the
 *  servers, people and channels this device knows (the logs, the person's own words). The
 *  machine's facts, the call's figures, crash events and the check's result hold none, and a
 *  known name that is an ordinary word ("Windows", "Max", "Voice") would blank them. */
export interface ReportSection {
  title: string;
  lines: string[];
  names: boolean;
}

/** One part as the report shows it: `== title ==`, then its lines or "(none)". */
export function sectionText(title: string, lines: string[]): string {
  return `== ${title} ==\n${lines.length ? lines.join("\n") : "(none)"}\n`;
}

/** The parts as text, each blanked: the known names in the lines of the parts that can carry
 *  them, the shapes everywhere (the titles are the report's own words). */
export function redactSections(sections: ReportSection[], known: KnownThing[]): string {
  return sections
    .map((s) =>
      sectionText(redact(s.title, []), s.lines.length ? [redact(s.lines.join("\n"), s.names ? known : [])] : []),
    )
    .join("\n");
}

// --- The issue page --------------------------------------------------------------------------

/** Where a new issue starts: VoIPC's repository, a form named after `template=`. The desktop
 *  app opens nothing else (problem_report.rs `ISSUE_BASE`, the same rule). */
export const ISSUE_BASE = "https://github.com/luki4fun/VoIPC/issues/new?template=";
export const ISSUE_TEMPLATES = ["problem-report.yml", "performance-check.yml"] as const;
export type IssueTemplate = (typeof ISSUE_TEMPLATES)[number];
/** The longest address `issueUrl` makes, and the longest the app opens. */
export const ISSUE_URL_MAX = 2048;

/** What an issue form is filled with: never the log or the report itself, which the person
 *  attaches. `summary` is the performance check's one-line result. */
export interface IssueFields {
  title: string;
  version: string;
  system: string;
  summary?: string;
}

/** The order the fields go in, and the order they are shortened in when the address would be
 *  too long: the title first. */
const FIELD_ORDER = ["title", "version", "system", "summary"] as const;
const SHORTEN_ORDER = ["title", "summary", "system", "version"] as const;

function buildUrl(template: IssueTemplate, f: IssueFields): string {
  let url = ISSUE_BASE + template;
  for (const key of FIELD_ORDER) {
    const value = f[key];
    if (value) url += `&${key}=${encodeURIComponent(value)}`;
  }
  return url;
}

/** `s` cut to `n` characters, with "…" where it was cut. */
function cutTo(s: string, n: number): string {
  const chars = Array.from(s);
  return chars.length <= n ? s : n === 0 ? "" : chars.slice(0, n).join("") + "…";
}

/**
 * The address of a new issue from `template`, its form filled with `fields`, URL-encoded and
 * at most `ISSUE_URL_MAX` bytes: when it would be longer the title is cut first, then the
 * summary, the system, the version. Example:
 * `issueUrl("performance-check.yml", { title: "Performance check", version, system, summary })`.
 */
export function issueUrl(template: IssueTemplate, fields: IssueFields): string {
  const f: IssueFields = { ...fields };
  for (const key of SHORTEN_ORDER) {
    const full = f[key] ?? "";
    if (buildUrl(template, f).length <= ISSUE_URL_MAX) break;
    // The longest cut that fits
    let lo = 0;
    let hi = Array.from(full).length;
    while (lo < hi) {
      const mid = Math.ceil((lo + hi) / 2);
      if (buildUrl(template, { ...f, [key]: cutTo(full, mid) }).length <= ISSUE_URL_MAX) lo = mid;
      else hi = mid - 1;
    }
    f[key] = cutTo(full, lo);
  }
  return buildUrl(template, f);
}

/** An address `issueUrl` could have made: the base, one of the forms, nothing but what
 *  `encodeURIComponent` leaves, at most `ISSUE_URL_MAX` bytes (problem_report.rs
 *  `issue_url_ok`, the same rule). */
export function issueUrlOk(url: string): boolean {
  if (!url.startsWith(ISSUE_BASE) || url.length > ISSUE_URL_MAX) return false;
  const rest = url.slice(ISSUE_BASE.length);
  const template = ISSUE_TEMPLATES.some((t) => rest.startsWith(t) && (rest.length === t.length || rest[t.length] === "&"));
  return template && /^[A-Za-z0-9\-._~%&=+!*'()]*$/.test(rest);
}

/** The system on one line for an issue's form: the OS, the first graphics adapter, the WebView
 *  or browser. No names: what the report's facts say of the machine. */
export function systemLine(parts: { os?: string | null; gpu?: string | null; webview?: string | null }): string {
  return [parts.os, parts.gpu, parts.webview]
    .map((p) => p?.trim())
    .filter((p): p is string => !!p)
    .join(" · ");
}

/** A file name for something saved now: `<prefix>-2026-12-17-2031.txt`, by the local clock.
 *  The report is `voipc-report`, the performance check's result `voipc-perf-check`. */
export function datedFileName(prefix: string, now: Date): string {
  const two = (n: number) => String(n).padStart(2, "0");
  return `${prefix}-${now.getFullYear()}-${two(now.getMonth() + 1)}-${two(now.getDate())}-${two(now.getHours())}${two(now.getMinutes())}.txt`;
}
