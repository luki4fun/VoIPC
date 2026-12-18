// invoke() dispatcher of the web client. Each entry mirrors the Tauri command
// of the same name in client/src-tauri/src/commands.rs: same arguments
// (camelCase, as the components pass them), same ClientMessage on the wire,
// same local side effects and error strings. Commands that only make sense
// with a native process (screen-share sending, the chat vault, sound files,
// global hotkeys) are stubs.
//
// The table is split by area under commands/; each entry mirrors the Tauri command of the
// same name.

import { connectionCommands } from "./commands/connection";
import { accountsCommands } from "./commands/accounts";
import { channelsCommands } from "./commands/channels";
import { chatCommands } from "./commands/chat";
import { filesCommands } from "./commands/files";
import { emotesCommands } from "./commands/emotes";
import { moderationCommands } from "./commands/moderation";
import { voiceCommands } from "./commands/voice";
import { shareCommands } from "./commands/share";
import { cameraCommands } from "./commands/camera";
import { perfCheckCommands } from "./commands/perf-check";
import { historyCommands } from "./commands/history";
import { soundsCommands } from "./commands/sounds";
import { configCommands } from "./commands/config";
import { problemReportCommands } from "./commands/problem-report";
import type { Args, Handler } from "./commands/args";

const handlers: Record<string, Handler> = {
  ...connectionCommands,
  ...accountsCommands,
  ...channelsCommands,
  ...chatCommands,
  ...filesCommands,
  ...emotesCommands,
  ...moderationCommands,
  ...voiceCommands,
  ...shareCommands,
  ...cameraCommands,
  ...perfCheckCommands,
  ...historyCommands,
  ...soundsCommands,
  ...configCommands,
  ...problemReportCommands,
};

/** Run one invoke() command. Unknown commands reject with an Error, failed ones with a string. */
export async function dispatch(cmd: string, args: Args): Promise<unknown> {
  const handler = Object.hasOwn(handlers, cmd) ? handlers[cmd] : undefined;
  if (!handler) throw new Error(`unknown command: ${cmd}`);
  try {
    return await handler(args);
  } catch (e) {
    throw e instanceof Error ? e.message : e;
  }
}
