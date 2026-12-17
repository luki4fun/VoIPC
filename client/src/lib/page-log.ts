// The page's own log for the problem report: its last warnings and errors (`console.warn`,
// `console.error`, and errors and promise rejections nobody caught), kept in memory only. The
// console still prints exactly what it printed; this keeps a copy.

/** Lines kept, newest last. */
export const PAGE_LOG_LINES = 500;
/** A longer line is cut here. */
const LINE_MAX = 2000;

type Level = "WARN" | "ERROR";

/** What one argument of a console call reads as in a line. */
function show(arg: unknown): string {
  if (typeof arg === "string") return arg;
  if (arg instanceof Error) {
    // The first frames say where; the rest is the framework
    const stack = arg.stack?.split("\n").slice(1, 4).map((l) => l.trim()).join(" | ");
    return `${arg.name}: ${arg.message}${stack ? ` (${stack})` : ""}`;
  }
  if (arg === undefined || arg === null || typeof arg !== "object") return String(arg);
  try {
    return JSON.stringify(arg) ?? String(arg);
  } catch {
    return String(arg);
  }
}

/** The kept lines and how they come in. */
export class PageLog {
  private kept: string[] = [];
  private readonly max: number;
  private readonly now: () => Date;

  constructor(max = PAGE_LOG_LINES, now: () => Date = () => new Date()) {
    this.max = max;
    this.now = now;
  }

  /** One line: the time, the level, the arguments as the console would join them. */
  note(level: Level, args: unknown[]): void {
    try {
      let text = args.map(show).join(" ");
      if (text.length > LINE_MAX) text = `${text.slice(0, LINE_MAX)} [cut]`;
      this.kept.push(`${this.now().toISOString()} ${level} page: ${text}`);
      if (this.kept.length > this.max) this.kept.splice(0, this.kept.length - this.max);
    } catch {
      // A line that cannot be made is not worth a second error
    }
  }

  /** `console.warn` and `console.error` keep a copy of each call, and print as before. */
  wrapConsole(target: Pick<Console, "warn" | "error">): void {
    for (const level of ["warn", "error"] as const) {
      const print = target[level];
      const tag: Level = level === "warn" ? "WARN" : "ERROR";
      target[level] = (...args: unknown[]) => {
        this.note(tag, args);
        print.apply(target, args);
      };
    }
  }

  /** Errors and promise rejections nobody caught. */
  listen(target: Pick<EventTarget, "addEventListener">): void {
    target.addEventListener("error", (e) => {
      const ev = e as ErrorEvent;
      const at = ev.filename ? ` at ${ev.filename}:${ev.lineno}:${ev.colno}` : "";
      this.note("ERROR", [`uncaught: ${ev.message ?? "error"}${at}`, ...(ev.error ? [ev.error] : [])]);
    });
    target.addEventListener("unhandledrejection", (e) => {
      this.note("ERROR", ["unhandled rejection:", (e as PromiseRejectionEvent).reason]);
    });
  }

  /** Keeps errors and rejections nobody caught from `win`, and copies `con`'s warnings and
   *  errors too unless `opts.console` is false. */
  install(con: Pick<Console, "warn" | "error">, win: Pick<EventTarget, "addEventListener">, opts: InstallOptions): void {
    if (opts.console) this.wrapConsole(con);
    this.listen(win);
  }

  /** The kept lines, oldest first. */
  lines(): string[] {
    return [...this.kept];
  }
}

/** How the page's log is kept. */
export interface InstallOptions {
  /** Wrap `console.warn` and `console.error`: false keeps the console as it is (main.ts says
   *  when). */
  console: boolean;
}

const pageLog = new PageLog();
let installed = false;

/** Starts keeping the page's log: once, in main.ts, before anything else can fail. */
export function installPageLog(opts: InstallOptions = { console: true }): void {
  if (installed || typeof window === "undefined") return;
  installed = true;
  pageLog.install(console, window, opts);
}

/** The page's last warnings and errors, oldest first. */
export function pageLogLines(): string[] {
  return pageLog.lines();
}
