import { mount, type Component } from "svelte";
import "./app.css";
import { buildLine } from "./lib/build-info";
import { paintRememberedTheme } from "./lib/theme-cache";
import { installPageLog } from "./lib/page-log";

// The page's warnings and errors, kept for a problem report: first, so nothing fails unseen.
// A self-test build leaves the console unwrapped: the test lanes judge a console error by its
// top frame (test-cdp.mjs), which a wrapper would always make the page's own. Errors and
// rejections nobody caught are kept in every build.
installPageLog({ console: !__SELFTEST__ });

// The palette this window last showed, before anything loads: the real one
// follows with the config, and until then the page is not a different colour
paintRememberedTheme();

const params = new URLSearchParams(window.location.search);
const app = document.getElementById("app")!;

// The app has no pages to reload: F5 or Ctrl+R in the Windows app took the call and every server
// with it (the menu's "Reload" is gone too, lib/context-menu.ts)
if (!__WEB__) {
  window.addEventListener("keydown", (e) => {
    if (e.key === "F5" || (e.ctrlKey && e.key.toLowerCase() === "r")) e.preventDefault();
  });
}

/** The app could not be drawn: a sentence and a button where an empty window would be. In plain
 *  DOM, since what failed may be anything the app is made of. */
function sayBroken(e: unknown) {
  console.error("VoIPC could not start:", e);
  const box = document.createElement("div");
  box.className = "starting";
  const words = document.createElement("p");
  words.textContent = `VoIPC could not start. ${__WEB__ ? "Check your connection and reload the page." : "Try again, or start VoIPC anew."} (${e instanceof Error ? e.message : String(e)})`;
  const again = document.createElement("button");
  again.textContent = __WEB__ ? "Reload" : "Try again";
  again.onclick = () => location.reload();
  box.append(words, again);
  app.replaceChildren(box);
}

/** Draws a window's component in place of the page's "is loading" line. */
function start<P extends Record<string, any>>(load: Promise<{ default: Component<P> }>, props: P) {
  load
    .then(({ default: Comp }) => {
      app.replaceChildren();
      mount(Comp, { target: app, props });
    })
    .catch(sayBroken);
}

// Says which build is running before anything else can fail. In the browser
// this is the quickest answer to "did that reload actually serve the new
// bundle?" — open the console, reload, read the line. The settings panel
// carries the same line for anyone who is not in devtools.
console.info(`%c${buildLine()}`, "color:#7aa2f7");

/**
 * Start applying the saved appearance preferences to this window.
 *
 * Every window that renders UI needs this, and the screen-share pop-out is a
 * separate webview with its own document — without its own call it would be the
 * one window still painted in the palette the user just changed away from.
 * Imported lazily so the `?selftest` path, which renders no components, does
 * not pull the theme machinery in at all.
 *
 * `loadOwnConfig` is for the pop-out, which has no App.svelte to hydrate the
 * stores for it. In the main window App.svelte's own `load_config` feeds
 * `hydrateUiPrefs`, so asking a second time would be one more round trip for an
 * answer already on its way. Until it arrives the defaults apply, and the
 * defaults are what app.css already paints.
 */
async function startAppearance(loadOwnConfig = false) {
  const { hydrateUiPrefs, startTheming } = await import("./lib/stores/ui-prefs");
  startTheming();
  if (!loadOwnConfig) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    const config = await invoke<{ ui_prefs?: unknown }>("load_config");
    hydrateUiPrefs(config.ui_prefs);
  } catch (e) {
    // A config that will not load is a cosmetic loss here, never a reason not
    // to show the stream.
    console.warn("Could not load appearance settings:", e);
  }
}

/** Without it the window has the default colours, which is no reason to show none. */
const noAppearance = (e: unknown) => console.warn("Could not apply the appearance settings:", e);

if (__SELFTEST__ && params.has("selftest")) {
  // Headless end-to-end test of the web client (see test-web.sh); test builds
  // only — in a release a crafted link would otherwise drive a hidden session
  import("./web/selftest").then((m) => m.run(params));
} else if (params.get("popout") === "screenshare") {
  startAppearance(true).catch(noAppearance);
  start(import("./lib/components/ScreenSharePopout.svelte"), { sharerName: params.get("sharer_name") || "Unknown" });
} else {
  startAppearance().catch(noAppearance);
  start(import("./App.svelte"), {});
}
