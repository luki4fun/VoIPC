// Moderation through the admin token session.
// Each entry mirrors the Tauri command of the same name.

import { fail, need, str, u32 } from "./args";
import type { Handler } from "./args";

export const moderationCommands: Record<string, Handler> = {
  admin_login: ({ server, token }) => need(server).sendControl({ AdminLogin: { token: str(token, "token") } }),
  admin_kick: ({ server, userId, reason }) =>
    need(server).sendControl({ AdminKick: { user_id: u32(userId, "userId"), reason: str(reason, "reason") } }),
  admin_ban: ({ server, userId, reason, durationSecs, account }) =>
    need(server).sendControl({
      AdminBan: {
        user_id: u32(userId, "userId"),
        reason: str(reason, "reason"),
        duration_secs: u32(durationSecs, "durationSecs"),
        account: account === true,
      },
    }),
  admin_restrict: ({ server, userId, voice, text, durationSecs, reason }) =>
    need(server).sendControl({
      AdminRestrict: {
        user_id: u32(userId, "userId"),
        voice: voice === true,
        text: text === true,
        duration_secs: u32(durationSecs, "durationSecs"),
        reason: str(reason, "reason"),
      },
    }),
  admin_ban_account: ({ server, name, reason, durationSecs }) =>
    need(server).sendControl({
      AdminBanAccount: { name: str(name, "name"), reason: str(reason, "reason"), duration_secs: u32(durationSecs, "durationSecs") },
    }),
  admin_unban: ({ server, id }) => {
    if (!Number.isSafeInteger(id) || (id as number) < 0) fail("id must be a ban's id");
    return need(server).sendControl({ AdminUnban: { id } });
  },
  admin_list_bans: ({ server }) => need(server).sendControl("AdminListBans"),
  admin_load: ({ server }) => need(server).sendControl("AdminLoad"),
  admin_bans_page: ({ server, search, offset }) =>
    need(server).sendControl({ AdminBansPage: { search: str(search, "search"), offset: u32(offset, "offset") } }),
};
