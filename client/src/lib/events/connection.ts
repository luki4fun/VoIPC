// What a connection says about itself: its relay's version and certificate, its latency, its end.

import { get } from "svelte/store";
import { connectionState, latency, viaTcp } from "../stores/connection.js";
import { channels, voice, channelNameById } from "../stores/channels.js";
import { addNotification } from "../stores/notifications.js";
import { activeDmUserId, activeTextChannelId, joinedTextChannelIds } from "../stores/chat-state.js";
import { cameraOnAtDrop } from "../stores/camera.js";
import { isSharingScreen } from "../stores/screenshare.js";
import { offAfterCut, roomAtDrop } from "../rejoin-rules.js";
import {
  disconnectServer,
  fromServer,
  noteAnswer,
  noteRelayRun,
  relayRun,
  resetServer,
  sayConnectionLost,
  startReconnect,
  updateNeeded,
  type UpdateNeeded,
} from "../connect.js";
import { serverName } from "../stores/servers.js";
import { savedServers } from "../stores/settings.js";
import { olderRelay } from "../stores/relay.js";
import { relayWentBack } from "../stores/noticing.js";
import { chatMods, mentionPower, reportTakers } from "../stores/powers.js";
import { restrictions } from "../stores/restrictions.js";
import { playDisconnectedSound } from "../sounds.js";
import { dropMediaKeyWait } from "../stores/media-key-wait.js";
import { dropUnreadable } from "../stores/key-health.js";
import { connectionDropped, linkAnswered } from "../stores/chat-outgoing.js";

/** What each of this area's server events does, by name (`listenTable`). */
export const connectionListeners = {
  // Refused for another protocol: ConnectDialog shows which side updates
  "update-needed": (server: string, d: Omit<UpdateNeeded, "server">) => updateNeeded.set({ server, ...d }),
  // An older relay's protocol and version: the banner, and what the app holds back there
  "relay-version": (server: string, d: { protocol: number; version: string | null }) => {
    olderRelay.of(server).set(d.version === null ? null : { protocol: d.protocol, version: d.version });
    if (relayWentBack(server, d.protocol)) {
      addNotification(
        `${fromServer(server)}this server spoke a newer protocol before. On the older one your app does not check its gates and hand-offs as it did. If nobody said it would go back, someone may be between you and it.`,
        "warning",
        0,
      );
    }
  },
  // First meeting with a self-signed server: what was pinned, to compare
  "tofu-pinned": (server: string, d: { fingerprint: string }) =>
    addNotification(
      `${serverName(server, get(savedServers))} uses its own certificate, and this app now trusts it. ` +
        `Its fingerprint is ${d.fingerprint}. Compare it with the one the server's operator gives you ` +
        `(voipc-server cert fingerprint). If it differs, disconnect, use "Forget pinned certificate", and do not use this server.`,
      "warning",
      0,
    ),
  // The relay's run (`GroupKeys`): a reconnect puts the user back in a room a person made
  // only on the same run (dive 6 F6)
  "relay-run": (server: string, data: { run: string }) => {
    if (typeof data?.run === "string") noteRelayRun(server, data.run);
  },
  "latency-update": (server: string, data: { ms: number; tcp?: boolean }) => {
    noteAnswer(server);
    linkAnswered(server, data.ms);
    latency.of(server).set(data.ms);
    viaTcp.of(server).set(data.tcp === true);
  },
  "connection-lost": (server: string, data: { reason: string }) => {
    const reason = data.reason;
    console.error(`Connection to ${server} lost:`, reason);
    sayConnectionLost(server, reason);

    // Session-scoped warnings die with the session
    dropMediaKeyWait(server);
    dropUnreadable(server);

    // Its ids go with the connection: a restarted relay numbers from 1 again,
    // and whoever gets a holder's old id must not call on everybody. The relay
    // says who holds it again at sign-in.
    mentionPower.of(server).set(new Set());
    chatMods.of(server).set(new Map());
    restrictions.of(server).set(new Map());
    reportTakers.of(server).set(null);

    // A second connection-lost during a reconnect (ServerShutdown is
    // followed by the socket closing) is the loop's business, not a
    // second loop's; neither is one while the first connect is running.
    if (get(connectionState.peek(server)) !== "connected") return;

    // Play disconnected sound on initial loss (not during reconnect retries)
    playDisconnectedSound();
    // Read here because this runs while the channel list is still ours: the
    // reconnect may land on a restarted server, where the ids are new but the
    // channels people were in are the same ones they would recognise. The text
    // channels by name; the voice room with what tells it from another room of
    // that name, and only if the call was on this server (dive 6 F6).
    const seat = get(voice);
    const seatRoom = seat?.server === server ? get(channels.peek(server)).find((c) => c.channel_id === seat.channelId) : undefined;
    const prevVoice = seatRoom ? roomAtDrop(seatRoom, relayRun(server)) : null;
    const off = seat?.server === server ? offAfterCut(cameraOnAtDrop(server), get(isSharingScreen)) : "";
    const prevText = [...get(joinedTextChannelIds.peek(server))]
      .map((id) => channelNameById(server, id))
      .filter((n) => n !== "");
    const shownText = get(activeDmUserId.peek(server)) === null ? get(activeTextChannelId.peek(server)) : null;
    const prevOpen = shownText === null ? "" : channelNameById(server, shownText);
    // What was written into the dead link says so, while the chats still have their people
    connectionDropped(server);
    // What the connection held goes now, the call with it if it was this
    // server's: a channel id is a slot in one server's run, and the
    // reconnect may land on a restarted server that hands them out again.
    // How many were online, read before the stores go: on a big relay the first try
    // waits its turn (dive 6 F5)
    const online = get(channels.peek(server)).find((c) => c.channel_id === 0)?.user_count ?? 0;
    resetServer(server);
    void startReconnect(server, { voice: prevVoice, off, text: prevText, open: prevOpen, online }, reason);
  },
  "server-disconnected": (server: string, data: { reason: string }) => {
    addNotification(`${fromServer(server)}${data.reason}`, "error", 0);
    // This server only, and closed before the socket is: the
    // connection-lost that follows is then for a server that is not open,
    // and is dropped before it can start the reconnect loop. Not
    // written to the open list — like a lost connection, it was not the
    // user's choice, and the next start tries again.
    void disconnectServer(server, { save: false });
  },
};
