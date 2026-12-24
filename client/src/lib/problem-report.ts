// The problem report as text: what this device knows of the app, the machine, the call it is
// in and its logs, and the person's own words, blanked by the one rule
// (problem-report-rules.ts `redact`) before anyone sees it. Where it goes, and that it goes only
// on a press, is ProblemReportDialog.svelte's.

import { invoke } from "@tauri-apps/api/core";
import { get } from "svelte/store";

import { appVersion, buildHash, buildLine } from "./build-info";
import {
  deviceModel,
  redact,
  redactSections,
  sectionText,
  systemLine,
  issueUrl,
  type KnownThing,
  type ReportSection,
} from "./problem-report-rules";
import { pageLogLines } from "./page-log";
import { probeCodec, type ShareCodec } from "./video-sink";
import { shareDiagnostics } from "./share-diagnostics";
import { splitAddress } from "./invite";
import { shortName } from "./username";
import type { CallStats } from "./call-stats";
import { isAndroidApp, isWeb } from "./stores/platform";
import { savedServers } from "./stores/settings";
import { openServers, serverId, triedServers } from "./stores/servers";
import { connectionState, username } from "./stores/connection";
import { olderRelay } from "./stores/relay";
import { account } from "./stores/account";
import { users } from "./stores/users";
import { channelRosters } from "./stores/rosters";
import { channels, previewUsers, voice } from "./stores/channels";
import { dmConversations } from "./stores/chat-state";
import { profiles, serverProfile } from "./stores/profiles";
import { lastPerfCheck } from "./stores/perf-check";
import {
  isSharingScreen,
  shareContent,
  shareFigures,
  shareFps,
  shareResolution,
  watchingUserId,
} from "./stores/screenshare";

/** `problem_report_facts`, on both backends (problem_report/facts.rs, web/backend/problem-report.ts). */
export interface BackendFacts {
  host: "desktop" | "android" | "browser";
  app_version: string;
  protocol: number;
  os: string;
  cpu: string | null;
  cores: number | null;
  ram_mb: number | null;
  gpus: string[];
  webview: string | null;
  monitors: string[];
  host_decodes: boolean | null;
  camera_support: { send: boolean; view: boolean } | null;
  media_foundation: string | null;
  /** Linux: where the camera opens, PipeWire's version, the camera nodes. */
  linux_camera?: string | null;
}

/** `problem_report_log`: the app's kept log (none in the browser) and Windows' crash events. */
export interface BackendLog {
  this_run: string[];
  previous_run: string[];
  dropped: number;
  /** Another VoIPC held the log folder when this one started: this run's log is in memory
   *  only, and the run before is not this one's to tell. */
  another_running: boolean;
  crashes: string[] | null;
}

/** The first line of this run's log when another VoIPC held the files. */
const ANOTHER_RUNNING = "Another VoIPC was running: this run's log is in memory only.";

export interface AudioDevice {
  name: string;
  is_default: boolean;
}

/** The devices a report lists: in the browser `problem_report_devices` (never opens one); on
 *  the desktop its device commands. */
export interface ReportDevices {
  inputs: AudioDevice[];
  outputs: AudioDevice[];
  cameras: { label: string }[];
}

/** The desktop's devices, from the commands its settings use. */
async function desktopDevices(): Promise<ReportDevices> {
  const [inputs, outputs, cameras] = await Promise.all([
    ask<AudioDevice[]>("get_input_devices"),
    ask<AudioDevice[]>("get_output_devices"),
    ask<{ label: string }[]>("camera_devices"),
  ]);
  return { inputs: inputs ?? [], outputs: outputs ?? [], cameras: cameras ?? [] };
}

/** A report gathered, all but the person's words. */
export interface GatheredReport {
  /** The build and the machine in a few lines, blanked: in every report. */
  basics: string;
  /** The technical details, blanked: the machine with its devices, the call, the logs. */
  details: string;
  /** The names blanked, as the stores held them when it was gathered. */
  known: KnownThing[];
  /** The issue form's fields, blanked. */
  version: string;
  system: string;
}

const host = isWeb ? "browser" : isAndroidApp ? "android" : "desktop";

/** Every name this device knows that a report must not carry, each with its spellings. */
export function knownThings(): KnownThing[] {
  const things: KnownThing[] = [];
  const saved = get(savedServers);
  const ids = new Set<string>([
    ...get(openServers),
    ...get(connectionState.all()).keys(),
    ...saved.map((s) => serverId(s.host, s.port)),
    ...triedServers,
  ]);
  for (const id of ids) {
    const { host: h, port } = splitAddress(id);
    const bookmark = saved.find((s) => serverId(s.host, s.port) === id);
    const relayName = get(serverProfile.peek(id))?.name;
    things.push({
      kind: "server",
      values: [id, h, `${h}:${port}`, bookmark?.name ?? "", bookmark?.host ?? "", relayName ?? ""],
    });
  }
  const person = (name: string | null | undefined) => {
    if (name) things.push({ kind: "user", values: [name, shortName(name)] });
  };
  for (const s of saved) person(s.username);
  for (const name of get(username.all()).values()) person(name);
  for (const a of get(account.all()).values()) person(a?.name);
  for (const list of get(users.all()).values()) list.forEach((u) => person(u.username));
  for (const list of get(previewUsers.all()).values()) list.forEach((u) => person(u.username));
  for (const rosters of get(channelRosters.all()).values()) {
    for (const list of rosters.values()) list.forEach((u) => person(u.username));
  }
  for (const list of get(dmConversations.all()).values()) list.forEach((c) => person(c.username));
  for (const byAccount of get(profiles.all()).values()) {
    for (const p of byAccount.values()) person(p.name);
  }
  for (const list of get(channels.all()).values()) {
    for (const c of list) if (c.name) things.push({ kind: "channel", values: [c.name] });
  }
  return things;
}

/** A call that fails (no call, an older backend) is a line saying so, never a broken report. */
async function ask<T>(cmd: string): Promise<T | null> {
  try {
    return await invoke<T>(cmd);
  } catch {
    return null;
  }
}

/** The page's view of the machine: its GPU as WebGL names it, its screen, what WebCodecs
 *  decodes. The same on every host. */
async function pageFacts(): Promise<{ lines: string[]; gpu: string | null; browser: string }> {
  const lines: string[] = [];
  let gpu: string | null = null;
  try {
    const canvas = document.createElement("canvas");
    const gl = canvas.getContext("webgl") ?? canvas.getContext("experimental-webgl");
    if (gl instanceof WebGLRenderingContext) {
      const info = gl.getExtension("WEBGL_debug_renderer_info");
      if (info) {
        gpu = String(gl.getParameter(info.UNMASKED_RENDERER_WEBGL));
        lines.push(`WebGL renderer: ${gpu} (vendor ${gl.getParameter(info.UNMASKED_VENDOR_WEBGL)})`);
      } else {
        lines.push(`WebGL renderer: ${gl.getParameter(gl.RENDERER)} (no debug renderer info)`);
      }
      gl.getExtension("WEBGL_lose_context")?.loseContext();
    } else {
      lines.push("WebGL: not available");
    }
  } catch (e) {
    lines.push(`WebGL: ${String(e)}`);
  }
  const nav = navigator as Navigator & { deviceMemory?: number };
  lines.push(
    `This window's screen: ${screen.width}x${screen.height}, device pixel ratio ${devicePixelRatio}, ` +
      `about ${await refreshRate()} Hz`,
    `Page: ${nav.hardwareConcurrency ?? "?"} logical cores` +
      (nav.deviceMemory ? `, about ${nav.deviceMemory} GiB memory (as the browser rounds it)` : ""),
    `User agent: ${nav.userAgent}`,
  );
  const codecs: ShareCodec[] = ["H264", "H265", "Vp8", "Vp9"];
  const found = await Promise.all(codecs.map((c) => probeCodec(c).catch(() => null)));
  lines.push(
    `WebCodecs decodes: ${codecs.map((c, i) => (found[i] ? `${c} (${found[i]})` : `${c} no`)).join(", ")}`,
  );
  const m = /(Firefox|Edg|OPR|Chrome|Version)\/(\d+)/.exec(nav.userAgent);
  const browser = m ? `${m[1] === "Version" ? "Safari" : m[1] === "Edg" ? "Edge" : m[1]} ${m[2]}` : "";
  return { lines, gpu, browser };
}

/** The display's refresh as the page's animation frames count it in half a second (a hidden
 *  page gets none: "unknown"). */
function refreshRate(): Promise<string> {
  return new Promise((resolve) => {
    let frames = 0;
    let first = 0;
    const done = setTimeout(() => resolve("unknown"), 1500);
    const tick = (t: number) => {
      if (frames === 0) first = t;
      frames++;
      if (t - first >= 500) {
        clearTimeout(done);
        resolve(String(Math.round(((frames - 1) * 1000) / (t - first))));
      } else {
        requestAnimationFrame(tick);
      }
    };
    requestAnimationFrame(tick);
  });
}

const yesNo = (b: boolean | null | undefined) => (b === null || b === undefined ? "unknown" : b ? "yes" : "no");

/** Everything but the person's words, blanked once. */
export async function gatherReport(): Promise<GatheredReport> {
  const [facts, log, page, devices, callStats, cameraStats] = await Promise.all([
    ask<BackendFacts>("problem_report_facts"),
    ask<BackendLog>("problem_report_log"),
    pageFacts(),
    isWeb ? ask<ReportDevices>("problem_report_devices") : desktopDevices(),
    get(voice) ? ask<CallStats>("get_call_stats") : Promise.resolve(null),
    get(voice) ? ask<unknown>("get_camera_stats") : Promise.resolve(null),
  ]);
  const { inputs, outputs, cameras } = devices ?? { inputs: [], outputs: [], cameras: [] };
  const known = knownThings();

  const states = get(connectionState.all());
  const older = get(olderRelay.all());
  const relays = [...states]
    .filter(([, s]) => s === "connected")
    .map(([id]) => {
      const o = older.get(id);
      // The server as the logs name it (`server-1`): this part is otherwise facts only
      return `${redact(id, known)}: protocol ${o ? `${o.protocol} (VoIPC ${o.version}, older than this app)` : "the same as this app's"}`;
    });

  const build = [
    buildLine(),
    `Host: ${host}${facts ? `, app ${facts.app_version}` : ""}`,
    `Protocol: ${facts?.protocol ?? "unknown"}`,
    ...(relays.length ? relays.map((r) => `Server ${r}`) : ["No server connected."]),
  ];

  const device = (d: AudioDevice) => `${deviceModel(d.name)}${d.is_default ? " (default)" : ""}`;
  const system = facts
    ? [
        `OS: ${facts.os}`,
        `CPU: ${facts.cpu ?? "unknown"}${facts.cores ? `, ${facts.cores} logical cores` : ""}`,
        `RAM: ${facts.ram_mb ? `${facts.ram_mb} MiB` : "unknown"}`,
        `GPUs: ${facts.gpus.length ? "" : "none listed"}`,
        ...facts.gpus.map((g) => `  - ${g}`),
        `WebView: ${facts.webview ?? (facts.host === "browser" ? "the browser itself" : "unknown")}`,
        `Screens: ${facts.monitors.length ? facts.monitors.join("; ") : "as the page says below"}`,
        `The WebView decodes video itself: ${yesNo(facts.host_decodes)}`,
        `Camera: ${facts.camera_support ? `can send ${yesNo(facts.camera_support.send)}, can view ${yesNo(facts.camera_support.view)}` : "unknown"}` +
          (facts.media_foundation ? `; Media Foundation: ${facts.media_foundation}` : ""),
        ...(facts.linux_camera ? [`Linux camera: ${facts.linux_camera}`] : []),
      ]
    : ["The backend did not answer with this machine's facts."];
  system.push(...page.lines);
  system.push(
    `Microphones: ${inputs.length ? inputs.map(device).join("; ") : "none listed"}`,
    `Speakers: ${outputs.length ? outputs.map(device).join("; ") : "none listed"}`,
    `Cameras: ${cameras.length ? cameras.map((c) => deviceModel(c.label) || "(name not given yet)").join("; ") : "none listed"}`,
  );

  const call: string[] = [];
  if (!get(voice)) {
    call.push("Not in a call.");
  } else {
    call.push(callStats ? `Voice: ${JSON.stringify(callStats)}` : "Voice: no figures");
    const figures = get(shareFigures);
    const sharing = get(isSharingScreen);
    const watching = get(watchingUserId) !== null;
    if (figures && (sharing || watching)) {
      call.push(
        shareDiagnostics(
          {
            figures,
            sharing,
            watching,
            content: get(shareContent),
            preset: { height: get(shareResolution), fps: get(shareFps) },
            host,
            version: appVersion,
          },
          new Date(),
        ),
      );
    }
    call.push(cameraStats ? `Cameras: ${JSON.stringify(cameraStats)}` : "Cameras: no figures");
  }

  const perf = get(lastPerfCheck);
  const pageLog = pageLogLines();
  // Only the logs carry the names this device knows; the facts, figures, the check's result
  // and the crash events get the shapes only (problem-report-rules.ts `ReportSection`)
  const parts: ReportSection[] = [
    { title: "System", lines: system, names: false },
    { title: "Call", lines: call, names: false },
    { title: "Last performance check", lines: [perf ? perf.text : "None run since the app started."], names: false },
  ];
  if (log && host !== "browser") {
    parts.push(
      {
        title: `App log, this run (${log.this_run.length} lines${log.dropped ? `, ${log.dropped} dropped while the writer was behind` : ""})`,
        lines: log.another_running ? [ANOTHER_RUNNING, ...log.this_run] : log.this_run,
        names: true,
      },
      { title: `App log, the run before (last ${log.previous_run.length} lines)`, lines: log.previous_run, names: true },
    );
  } else if (!log) {
    parts.push({ title: "App log", lines: ["The backend did not answer with its log."], names: false });
  }
  parts.push({ title: `Page warnings and errors (${pageLog.length})`, lines: pageLog, names: true });
  if (log?.crashes) {
    parts.push({ title: "Crashes of VoIPC and its WebView, last 7 days (Windows event log)", lines: log.crashes, names: false });
  }

  const webview = facts?.webview ?? page.browser;
  const machine = systemLine({ os: facts?.os, gpu: facts?.gpus[0] ?? page.gpu, webview });
  return {
    basics: redactSections([{ title: "Build", lines: [...build, machine], names: false }], known),
    details: redactSections(parts, known),
    known,
    version: redact(`${appVersion} (${buildHash})`, []),
    system: redact(machine, []),
  };
}

/** A report where gathering one failed (`why`): the build alone, for the words to go with. */
export function bareReport(why: string): GatheredReport {
  const lines = [buildLine(), `The rest could not be gathered: ${why}`];
  const version = `${appVersion} (${buildHash})`;
  return { basics: redactSections([{ title: "Build", lines, names: false }], []), details: "", known: [], version, system: "" };
}

/** What the person puts into a report. */
export interface ReportWords {
  words: string;
  /** What VoIPC said, for a report asked for from an error. */
  about: string;
  /** How to reach them, as they typed it: the one part that is not blanked. */
  contact: string;
  /** Whether the technical details go along. */
  details: boolean;
}

/** The whole report: a header, the person's words (blanked by the same rule), what VoIPC said,
 *  the build, and the details where they were asked for. */
export function reportText(g: GatheredReport, said: ReportWords, now: Date): string {
  const words = said.words.trim();
  const contact = said.contact.trim();
  return [
    "VoIPC problem report",
    `Made ${now.toISOString()}. It leaves this device only if you send or attach it.`,
    "Names and addresses are blanked: server-1, user-2, channel-3, <ip>, <host>, <url>, <email>, <user>, <path>, <hex>.",
    "",
    sectionText("What happened", [words ? redact(words, g.known, true) : "(not filled in)"]),
    ...(contact ? [sectionText("Contact", [contact])] : []),
    ...(said.about ? [sectionText("What VoIPC said", [redact(said.about, g.known)])] : []),
    g.basics,
    ...(said.details ? [g.details] : []),
  ].join("\n");
}

/** The issue page for this report: its title from the first line of the person's words. */
export function reportIssueUrl(g: GatheredReport, words: string): string {
  const first = words.trim().split("\n")[0]?.trim() ?? "";
  return issueUrl("problem-report.yml", {
    title: first ? redact(first, g.known, true) : "Problem report",
    version: g.version,
    system: g.system,
  });
}
