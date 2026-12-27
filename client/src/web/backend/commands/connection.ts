// Connecting to a relay and leaving it.
// Each entry mirrors the Tauri command of the same name.

import { connect } from "../connecting";
import { type AccountArgs } from "../account";
import { fail, optStr, str } from "./args";
import type { Handler } from "./args";

/** The `account` argument of `connect`: checked here, the trust boundary for a web build. */
function accountArgs(raw: unknown): AccountArgs | undefined {
  if (raw === undefined || raw === null) return undefined;
  const a = raw as Record<string, unknown>;
  switch (a.kind) {
    case "login":
      return { kind: "login", password: str(a.password, "password") };
    case "register":
      return { kind: "register", password: str(a.password, "password"), invite: a.invite == null ? null : str(a.invite, "invite") };
    case "device":
      return { kind: "device", auto: a.auto === true };
    case "reset":
      return { kind: "reset", recovery: str(a.recovery, "recovery"), password: str(a.password, "password") };
    case "provider":
      return { kind: "provider", ticket: a.ticket as number[], invite: optStr(a.invite, "invite") };
    default:
      fail("unknown account sign-in");
  }
}

export const connectionCommands: Record<string, Handler> = {
  connect: ({ address, username, account }) => {
    const addr = str(address, "address");
    const name = str(username, "username");
    if (addr.length === 0 || addr.length > 253) fail("address must be 1-253 characters");
    // 32 characters for the name and 5 for its "#0000" tag; the server checks each part.
    // A provider's sign-in has no name yet: its answer decides the account.
    const args = accountArgs(account);
    if ((name.length === 0 && args?.kind !== "provider") || [...name].length > 37) fail("username must be 1-32 characters");
    return connect(addr, name, args);
  },
};
