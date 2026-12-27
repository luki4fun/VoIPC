// Everything the app can have open in front of its layout, closed at once: the way out when one of
// them cannot be drawn (App.svelte), which would fail again as long as it is asked for.

import { get } from "svelte/store";
import { showConnectDialog } from "../connect.js";
import { accountPrompt } from "./account.js";
import { stepUp } from "./admin-ops.js";
import { showAdminLogin, showAdminPanel } from "./admin-ui.js";
import { inviteLinkPopup, nsfwPrompt, passwordEditChannelId, passwordPromptChannelId, settingsAsk } from "./channel-ui.js";
import { answerConfirm } from "./confirm.js";
import { serverAddress } from "./connection.js";
import { pendingInvites } from "./invites.js";
import { pendingPokes } from "./pokes.js";
import { showSourcePicker } from "./screenshare.js";
import { adminAction, pokeTarget, userMenu } from "./user-menu.js";

export function closeAllDialogs(): void {
  for (const shown of [showConnectDialog, showAdminLogin, showAdminPanel, showSourcePicker]) shown.set(false);
  for (const about of [accountPrompt, inviteLinkPopup, nsfwPrompt, passwordEditChannelId, passwordPromptChannelId, settingsAsk]) about.set(null);
  for (const about of [adminAction, pokeTarget, userMenu]) about.set(null);
  for (const waiting of [pendingInvites, pendingPokes]) waiting.set([]);
  stepUp.of(get(serverAddress)).set(null);
  answerConfirm(false);
}
