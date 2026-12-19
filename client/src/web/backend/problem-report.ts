// The problem report's browser half, as problem_report.rs is the desktop's: the facts a
// browser can tell of its machine and its devices, no native log (the page's own log carries the
// browser's warnings), and opening the report's GitHub issue page, nothing else. Nothing is sent.

import { issueUrlOk } from "../../lib/problem-report-rules";
import type { BackendFacts, BackendLog, ReportDevices } from "../../lib/problem-report";
import { Camera } from "./camera";
import { loadWasm } from "./wasm";

/** What Chromium's client hints add to the user agent: the system's real version. */
interface UaData {
  platform?: string;
  getHighEntropyValues?(hints: string[]): Promise<{ platformVersion?: string; architecture?: string; model?: string }>;
}

/** The system on one line, as far as the browser says: Windows 10 and 11 tell apart only by
 *  the client hints' platform version (13 and up is 11). */
async function osLine(): Promise<string> {
  const ua = (navigator as Navigator & { userAgentData?: UaData }).userAgentData;
  if (!ua?.getHighEntropyValues) return navigator.platform || "unknown";
  try {
    const v = await ua.getHighEntropyValues(["platformVersion", "architecture", "model"]);
    const platform = ua.platform ?? "";
    let name = platform;
    if (platform === "Windows" && v.platformVersion) {
      const major = Number(v.platformVersion.split(".")[0]);
      name = major >= 13 ? "Windows 11" : major > 0 ? "Windows 10" : "Windows 7 or 8";
    }
    return [name, v.platformVersion && `(platform ${v.platformVersion})`, v.architecture, v.model]
      .filter(Boolean)
      .join(" ");
  } catch {
    return ua.platform || navigator.platform || "unknown";
  }
}

export async function problemReportFacts(): Promise<BackendFacts> {
  let protocol = 0;
  let version = "unknown";
  try {
    const api = await loadWasm();
    protocol = api.protocolVersion();
    version = api.appVersion();
  } catch {
    // The report still goes without them: its build line says the page's version
  }
  return {
    host: "browser",
    app_version: version,
    protocol,
    os: await osLine(),
    // The page's own facts say what a browser tells of these
    cpu: null,
    cores: null,
    ram_mb: null,
    gpus: [],
    webview: null,
    monitors: [],
    // The page decodes every picture itself (WebCodecs)
    host_decodes: true,
    camera_support: Camera.support(),
    media_foundation: null,
    linux_camera: null,
  };
}

/** No native log here: the page's warnings and errors are the browser's log. */
export function problemReportLog(): BackendLog {
  return { this_run: [], previous_run: [], dropped: 0, another_running: false, crashes: null };
}

/** What a device the browser does not name yet reads as (no microphone or camera allowed). */
export const HIDDEN_NAME = "hidden by the browser";

/** The microphones, speakers and cameras as the browser lists them, for the report only. Never
 *  asks for the microphone to read their names, as the voice settings' list does (audio.ts): a
 *  report must not raise a prompt or open a device. */
export async function problemReportDevices(): Promise<ReportDevices> {
  let all: MediaDeviceInfo[] = [];
  try {
    all = (await navigator.mediaDevices?.enumerateDevices?.()) ?? [];
  } catch {
    // None listed: the report says so
  }
  const audio = (kind: MediaDeviceKind) => {
    const list = all.filter((d) => d.kind === kind);
    const hasDefault = list.some((d) => d.deviceId === "default");
    return list.map((d, i) => ({
      name: d.label || HIDDEN_NAME,
      is_default: hasDefault ? d.deviceId === "default" : i === 0,
    }));
  };
  return {
    inputs: audio("audioinput"),
    outputs: audio("audiooutput"),
    cameras: all.filter((d) => d.kind === "videoinput").map((d) => ({ label: d.label || HIDDEN_NAME })),
  };
}

/** Opens the issue page in a new tab, after the check the desktop makes (problem_report.rs). */
export function problemReportOpenIssue(url: string): void {
  if (!issueUrlOk(url)) throw "Not a VoIPC issue page: not opening it.";
  window.open(url, "_blank", "noopener");
}
