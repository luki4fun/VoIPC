// Profiles, badges and powers: who people are here and what they may do, as the backend reports them.

import { groupStyles } from "../stores/channels.js";
import { onPostsHidden } from "../stores/chat-hides.js";
import type { GroupStyle } from "../member-sections.js";
import type { WireProfile } from "../profile-rules.js";
import { myBadges, onChatMods, onMentionPower, onReportTakers } from "../stores/powers.js";
import { onPicture, onProfiles, onServerProfile } from "../stores/profiles.js";

type ServerProfileEvent = Parameters<typeof onServerProfile>[1];

/** What each of this area's server events does, by name (`listenTable`). */
export const profilesListeners = {
  "profiles": (server: string, list: WireProfile[]) => onProfiles(server, list),
  "profile-picture": (server: string, p: { hash: number[]; image: number[] }) => {
    void onPicture(server, p.hash, p.image);
  },
  "server-profile": (server: string, p: ServerProfileEvent) => onServerProfile(server, p),
  "mention-power": (server: string, p: { user_ids: number[]; on: boolean }) =>
    onMentionPower(server, p.user_ids, p.on),
  "chat-mods": (server: string, d: { mods: { account: number[]; hide: boolean; admin: boolean }[] }) =>
    onChatMods(server, d.mods),
  "posts-hidden": (server: string, d: { marks: Parameters<typeof onPostsHidden>[1] }) => onPostsHidden(server, d.marks),
  "report-takers": (server: string, d: { takers: Parameters<typeof onReportTakers>[1] }) => onReportTakers(server, d.takers),
  "my-badges": (server: string, badges: string[]) => {
    myBadges.of(server).set(badges);
  },
  "group-styles": (server: string, styles: GroupStyle[]) => {
    groupStyles.of(server).set(styles);
  },
};
