<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { onMount, untrack } from "svelte";
  import { get } from "svelte/store";
  import { startFileRetain } from "./lib/files";

  import ConnectDialog from "./lib/components/ConnectDialog.svelte";
  import ScreenShareSourcePicker from "./lib/components/ScreenShareSourcePicker.svelte";
  import SettingsPanel from "./lib/components/SettingsPanel.svelte";
  import Toast from "./lib/components/Toast.svelte";
  import FailedPane from "./lib/components/FailedPane.svelte";
  import ProblemReportDialog from "./lib/components/ProblemReportDialog.svelte";
  import AudioResumeBanner from "./lib/components/AudioResumeBanner.svelte";
  import PerfCheckInvite from "./lib/components/PerfCheckInvite.svelte";
  import ConfirmDialog from "./lib/components/ConfirmDialog.svelte";
  import InvitePopup from "./lib/components/InvitePopup.svelte";
  import PokePopup from "./lib/components/PokePopup.svelte";
  import VoiceKeys from "./lib/components/VoiceKeys.svelte";
  import LayoutSetup from "./lib/components/LayoutSetup.svelte";
  import ModernShell from "./lib/components/modern/ModernShell.svelte";
  import StageShell from "./lib/components/stage/StageShell.svelte";
  import UserContextMenu from "./lib/components/UserContextMenu.svelte";
  import SharePreview from "./lib/components/SharePreview.svelte";
  import ChannelDialogs from "./lib/components/ChannelDialogs.svelte";
  import AccountPrompts from "./lib/components/AccountPrompts.svelte";
  import AdminDialogs from "./lib/components/AdminDialogs.svelte";

  import {
    connectionState,
    serverAddress,
    isMuted,
    isDeafened,
    pendingInvite,
    pendingJoin,
  } from "./lib/stores/connection.js";
  import {
    layoutArrived,
    channels,
    currentChannelId,
    voice,
    voiceChannel,
    voiceServer,
    voiceUsers,
  } from "./lib/stores/channels.js";
  import { blocked } from "./lib/stores/blocks.js";
  import { silenceChanges } from "./lib/block-rules.js";
  import { askAboutCrash } from "./lib/crash-ask.js";
  import { addNotification, tellDeveloper } from "./lib/stores/notifications.js";
  import { askStorageTrouble, storageTroubleAppListeners } from "./lib/stores/storage-trouble.js";
  import { onNotificationClick, withdrawNotification } from "./lib/desktop-notify.js";
  import { initUpdates } from "./lib/stores/updates.js";
  import { authorsHere, quietBlockedDms } from "./lib/stores/chat.js";
  import {
    activeDmUserId,
    activeDmUsername,
    activeTextChannelId,
    dmConversations,
    dmKey,
    chatUnlocked,
  } from "./lib/stores/chat-state.js";
  import { flushChatSave } from "./lib/stores/chat-save.js";
  import { startExpirySweep } from "./lib/stores/chat-expiry.js";
  import { clearChannelUnread, markRead } from "./lib/stores/chat-unread.js";
  import ChatHistorySetup from "./lib/components/ChatHistorySetup.svelte";
  import AudioSetup from "./lib/components/AudioSetup.svelte";
  import { parseInviteFragment, parseJoinFragment } from "./lib/invite.js";
  import {
    listenAppTable,
    listenTable,
    reconnectAll,
    reconnectInfo,
    withReloadServers,
    autoConnectList,
    serverId,
    showConnectDialog,
  } from "./lib/connect.js";
  import { openServers } from "./lib/stores/servers.js";
  import { REJOIN_MS, callService, type CallService } from "./lib/call-service-rules.js";
  import {
    inputDevice,
    outputDevice,
    volume,
    pttKey,
    pttHoldMode,
    noiseSuppression,
    rememberConnection,
    lastHost,
    lastPort,
    lastUsername,
    lastAcceptSelfSigned,
    autoConnect,
    savedServers,
    soundSettings,
    inputGain,
    muteKey,
    deafenKey,
    chatHistoryDisabled,
    chatHistoryLater,
    shareChannelHistory,
    helpHoldKeys,
    maxConversations,
    screenShareCodec,
    spatialAudio,
    screenAudioSpatial,
    AUDIO_SETUP_VERSION,
    audioSetupVersion,
    audioSetupRequested,
    defaultServer,
  } from "./lib/stores/settings.js";
  import type { AppConfig, SavedServer } from "./lib/stores/settings.js";
  import {
    hydrateUiPrefs,
    layoutAskedVersion,
    uiLayout,
    uiPrefs,
    uiPrefsReady,
  } from "./lib/stores/ui-prefs.js";
  import { gkListeners } from "./lib/stores/gk.js";
  import { metered } from "./lib/stores/emotes.js";
  import { olderRelay } from "./lib/stores/relay.js";
  import { community } from "./lib/relay-rules.js";
  import { flushMarks } from "./lib/stores/marks.js";
  import { networkChanged } from "./lib/stores/quiet.js";
  import { confirmAction } from "./lib/stores/confirm.js";
  import {
    askNsfwConsent,
    autoJoinTextChannels,
    forgetLeft,
    keepLinkPassword,
    openJoinedTextChannel,
    openPlace,
    previewChannel,
    settingsAsk,
    firstVisit,
    selectChannel,
  } from "./lib/stores/channel-ui.js";
  import { isPreviewing } from "./lib/stores/roster.js";
  import { askProfiles } from "./lib/stores/profiles.js";
  import { MAX_CONVERSATIONS } from "./lib/chat-rules.js";
  import { LAYOUT_PICKER_VERSION } from "./lib/ui-prefs.js";
  import { voiceMode, vadThreshold } from "./lib/stores/voice.js";
  import { chatOnScreen, isMobile, isWeb } from "./lib/stores/platform.js";
  import { centreView, clearRoom, currentProximity, positions, syncing } from "./lib/stores/room.js";
  import { cleanLane, micLane, silenceUser, silencedIds } from "./lib/stores/mixer.js";
  import {
    watchingUserId,
    isSharingScreen,
    viewerCount,
    shareResolution,
    shareFps,
    shareContent,
    showSourcePicker,
    screenAudioSending,
    screenAudioReceiving,
    poppedOut,
    getPopoutWindow,
    setPopoutWindow,
    previewShown,
    previewWidth,
  } from "./lib/stores/screenshare.js";
  import { callViewShown } from "./lib/stores/call-view.js";
  import { clearShareStats, sampleShareStats } from "./lib/stores/share-stats.js";
  import { offerWebViewDecoding } from "./lib/native-view.js";
  import { dropMediaKeyWaitElsewhere } from "./lib/stores/media-key-wait.js";
  import { connectionListeners } from "./lib/events/connection.js";
  import { filesListeners } from "./lib/events/files.js";
  import { rosterListeners } from "./lib/events/roster.js";
  import { channelsListeners } from "./lib/events/channels.js";
  import { profilesListeners } from "./lib/events/profiles.js";
  import { moderationListeners } from "./lib/events/moderation.js";
  import { e2eListeners } from "./lib/events/e2e.js";
  import { messagingAppListeners, messagingListeners } from "./lib/events/messaging.js";
  import { invitesListeners } from "./lib/events/invites.js";
  import { shareAppListeners, shareListeners } from "./lib/events/share.js";
  import { cameraListeners } from "./lib/events/camera.js";
  import "./lib/stores/camera-away.js";
  import "./lib/stores/share-away.js";
  import { sdkAppListeners } from "./lib/events/sdk.js";
  import { voiceAppListeners } from "./lib/events/voice.js";
  import { lifecycleAppListeners } from "./lib/events/lifecycle.js";
  import { closeAllDialogs } from "./lib/stores/close-dialogs.js";
  import { pageInFront, pageShownAppListeners, setWindowFocused } from "./lib/stores/page-shown.js";

  let showSettings = $state(false);

  /** An error while drawing, which a boundary keeps from the rest of the window: still an error
   *  in the console, for the report and the test lanes. */
  const drawingFailed = (e: unknown) => console.error("drawing failed:", e);
  /** Out of a dialog that cannot be drawn: closed first, or it would fail again. */
  function closeFailedDialogs(reset: () => void) {
    showSettings = false;
    closeAllDialogs();
    reset();
  }
  $effect(() => {
    if ($settingsAsk) showSettings = true;
  });

  // Deferred auto-connect: waits for chat history to be unlocked first
  let pendingAutoConnect = $state<SavedServer[] | null>(null);
  // The media-key warning follows the call (media-key-wait.ts)
  $effect(() => {
    dropMediaKeyWaitElsewhere($voiceServer);
  });

  // Every server's state and list at once, for what runs per server
  const connectionStates = connectionState.all();
  const reconnects = reconnectInfo.all();
  const channelLists = channels.all();
  // The call's, for what follows voice rather than the view
  const voiceState = connectionState.at(voiceServer);

  // ── First-run audio setup ──────────────────────────────────────────────
  //
  // Shown on the first connection this install has ever made, from Settings on
  // demand, and — as a single step — when a device somebody chose is no longer
  // there. Never on Android, which has one microphone and one earpiece and no
  // mic test to drive.
  let missingDevice = $state<"input" | "output" | null>(null);
  let audioSetupDone = $state(false);
  const audioSetupOnly = $derived(
    $audioSetupVersion >= AUDIO_SETUP_VERSION && !$audioSetupRequested
      ? (missingDevice ?? undefined)
      : undefined,
  );
  const showAudioSetup = $derived(
    $connectionState === "connected" &&
      !($isMobile && !isWeb) &&
      !audioSetupDone &&
      ($audioSetupVersion < AUDIO_SETUP_VERSION || $audioSetupRequested || missingDevice !== null),
  );

  // ── First-run layout choice ────────────────────────────────────────────
  //
  // After the audio setup, and for the same reason it is where it is: they are
  // connected, in no voice channel yet, and expecting to be asked things. Audio first, because a microphone nobody can hear is what
  // ruins a call and a layout is not.
  let layoutPickerDone = $state(false);
  const showLayoutSetup = $derived(
    $connectionState === "connected" &&
      !showAudioSetup &&
      !layoutPickerDone &&
      $layoutAskedVersion < LAYOUT_PICKER_VERSION,
  );

  function closeLayoutSetup() {
    // Skipping writes nothing, so the offer stands next time — but not again
    // this session, which is how a helpful thing becomes an obstacle.
    layoutPickerDone = true;
  }

  function closeAudioSetup() {
    audioSetupRequested.set(false);
    missingDevice = null;
    // Skipping leaves the version at 0 so the offer stands next time, but not
    // for the rest of *this* session: being asked again on every reconnect is
    // how a helpful thing becomes an obstacle.
    audioSetupDone = true;
    invoke<AppConfig>("load_config")
      .then((c) => audioSetupVersion.set(c.audio_setup_version ?? 0))
      .catch(() => {});
  }

  // A block silences someone in the call, whichever server is on screen: only the
  // voice server's roster may drive this, since `set_user_volume` has no server and
  // an id on another one is a stranger. By volume alone, which the relay never sees.
  const voiceBlocked = blocked.at(voiceServer);
  $effect(() => {
    const changes = silenceChanges($voiceUsers, $voiceBlocked, !!$voiceChannel?.anonymous, silencedIds());
    untrack(() => {
      for (const { id, on } of changes) void silenceUser(id, on);
    });
  });

  // What someone newly blocked had waiting stops counting, on every open server
  const everyBlocked = blocked.all();
  $effect(() => {
    const servers = [...$everyBlocked.keys()];
    untrack(() => servers.forEach(quietBlockedDms));
  });

  // A server can ask every client into a text channel; the ones this user
  // walked out of are skipped. Every open server, not just the one on screen.
  //
  // Driven from both the list and the connection rather than from the
  // `channel-list` event, because the event arrives first: the server sends the
  // channel list as part of logging in, while the command that would join is
  // refused with "Not connected" until `connect` has finished storing the
  // session. Joining is idempotent, so running this again costs nothing.
  $effect(() => {
    for (const [server, state] of $connectionStates) {
      if (state === "connected") autoJoinTextChannels(server, $channelLists.get(server) ?? []);
    }
  });

  // The names of everyone on this device for that server, once a connection and in pages of
  // their own: drawn later they cost nothing, where asking then would say which channel is
  // on screen. An archive unlocked after connecting brings more of them.
  $effect(() => {
    void $chatUnlocked;
    for (const [server, state] of $connectionStates) {
      if (state === "connected") untrack(() => {
        if (community(get(olderRelay.peek(server))?.protocol ?? null)) askProfiles(server, authorsHere(server));
      });
    }
  });

  // Only once the layout that names it has come, which is a frame of its own behind
  // the sign-in: deciding earlier would use up this device's one welcome on nothing.
  // And only for the server on screen: one coming up in the background must not
  // pull the view to it.
  $effect(() => {
    const server = $serverAddress;
    if (!server || !$layoutArrived || $connectionStates.get(server) !== "connected") return;
    if (($channelLists.get(server) ?? []).length > 0) untrack(() => welcomeOnce(server));
  });

  /** The first time on this server on this device, with nothing else open: its
   *  welcome channel, if it has one. */
  function welcomeOnce(server: string) {
    if (server !== get(serverAddress) || get(activeTextChannelId) !== null || get(activeDmUserId) !== null) return;
    const channel = firstVisit(server);
    if (channel) selectChannel(channel);
  }

  // A saved device that is no longer plugged in: the name is all we store
  // (cpal has no stable id, and a browser's deviceId is wiped with site data),
  // so a name that is not in the list is a device that went away.
  $effect(() => {
    if ($connectionState !== "connected" || ($isMobile && !isWeb)) return;
    void (async () => {
      try {
        const wanted = { input: get(inputDevice), output: get(outputDevice) };
        if (!wanted.input && !wanted.output) return;
        const [ins, outs] = await Promise.all([
          invoke<{ name: string }[]>("get_input_devices"),
          invoke<{ name: string }[]>("get_output_devices"),
        ]);
        if (wanted.input && !ins.some((d) => d.name === wanted.input)) missingDevice = "input";
        else if (wanted.output && !outs.some((d) => d.name === wanted.output))
          missingDevice = "output";
      } catch {
        // Enumeration failing is its own toast elsewhere; do not stack another
      }
    })();
  });
  // Invite link: join the named channel once its server is connected and its
  // channel list is known (set from the URL fragment in onMount or by the
  // connect dialog). An invite that does not name its server yet — the URL's
  // — is for the first server on screen, the one the page came from.
  $effect(() => {
    const inv = $pendingInvite;
    const server = inv?.server ?? $serverAddress;
    if (!inv || !server) return;
    const list = $channelLists.get(server) ?? [];
    if ($connectionStates.get(server) !== "connected" || list.length === 0) return;
    const ch = list.find((c) => c.name === inv.channel);
    // Its question comes after the first run's own, not on top of them: this runs again when
    // they close
    if (ch && !ch.text && (showAudioSetup || showLayoutSetup)) return;
    pendingInvite.set(null);
    if (!ch) {
      addNotification(`The invite's channel "${inv.channel}" does not exist on this server`, "warning");
      return;
    }
    const join = () => {
      const password = inv.password;
      if (password) keepLinkPassword(server, ch, password);
      return invoke("join_channel", { server, channelId: ch.channel_id, password }).then(
        // A text channel the link names is the one to show (V-01), and
        // following it undoes having left it, as Join does
        () => {
          if (!ch.text) return;
          forgetLeft(server, ch.channel_id);
          if (server === get(serverAddress)) openJoinedTextChannel(server, ch.channel_id, ch.name);
        },
        (e: unknown) => {
          addNotification(`Could not join #${ch.name}: ${e}`, "error");
        },
      );
    };
    // A link is somebody else's idea: an 18+ channel still asks first
    const joinAsked = () => {
      if (askNsfwConsent(server, ch.channel_id, () => void join())) void join();
    };
    if (ch.text) {
      // A text channel seats nobody: open it
      joinAsked();
      return;
    }
    // A voice channel is a seat with a microphone, and a seat needs an ask
    // (0.10.0): the link shows the channel, then asks (S-048)
    if (ch.channel_id === get(currentChannelId.peek(server))) return;
    if (server === get(serverAddress)) previewChannel(ch.channel_id);
    void confirmAction({
      title: `Join voice in ${ch.name}?`,
      body: "An invite link opened this channel. Joining puts you in its call, with your microphone as you have it set.",
      confirm: "Join voice",
    }).then((ok) => {
      if (ok) joinAsked();
    });
  });

  // What a connection held — admin, the channel list, rosters, the chat's
  // subscriptions and conversations — is forgotten with it, per server, by
  // `resetServer` in connect.ts: on a Disconnect, and when the connection is
  // lost. The call's state goes when voice leaves a server (voice.ts).

  // Trigger auto-connect only after chat history password has been entered
  // (or the vault was skipped, or left locked for this session: "Not now")
  $effect(() => {
    if (pendingAutoConnect && ($chatUnlocked || $chatHistoryDisabled || $chatHistoryLater)) {
      const list = pendingAutoConnect;
      pendingAutoConnect = null;
      reconnectAll(list);
    }
  });

  // ── Our share's capture ──
  //
  // Native capture runs while anybody watches, or while our own preview is on
  // screen — then with nothing encoded or sent until a viewer arrives
  // (FrameProcessor::process). The browser previews straight from its
  // MediaStream, so there only viewers start the encoder. No "capturing" flag
  // here: Rust also stops capture by itself (stop, a channel move, a failed
  // source switch), and both commands are safe to repeat.
  const captureWanted = $derived(
    $isSharingScreen && ($viewerCount > 0 || (!isWeb && $previewShown)),
  );
  $effect(() => {
    if (captureWanted) {
      const [resolution, fps, content] = untrack(() => [$shareResolution, $shareFps, $shareContent]);
      invoke("start_screen_capture", { resolution, fps, content }).catch((e: any) => {
        console.error("Failed to start capture:", e);
        addNotification(`Failed to start screen capture: ${e}`, "error");
      });
    } else if (untrack(() => $isSharingScreen)) {
      invoke("stop_screen_capture").catch((e: any) => console.error("Failed to stop capture:", e));
    }
  });

  // The capture task renders the preview only while it is on screen
  $effect(() => {
    if (isWeb) return;
    invoke("set_share_preview", { on: $previewShown, width: $previewWidth }).catch(() => {});
  });

  // Close pop-out window when watching stops
  $effect(() => {
    if ($watchingUserId === null) {
      const win = getPopoutWindow();
      if (win) {
        win.destroy().catch(() => {});
        setPopoutWindow(null);
        poppedOut.set(false);
      }
    }
  });

  // Proximity switched off under us (an admin or the creator changed it):
  // close the room and forget the layout.
  $effect(() => {
    if ($currentProximity === "off") {
      // Only the room is proximity-gated; the mixer works in any channel
      if ($centreView === "room") centreView.set("chat");
      if ($positions.size > 0 || $syncing) clearRoom();
    }
  });

  // Clear unread for the channel the pane is actually showing, when returning
  // from DM view. Not `$currentChannelId`: with a text channel open, that one
  // is the voice room next door, whose badge is the user's to keep. Nothing
  // while the shell shows no chat, or the person looks at another window: then it is read once
  // the chat, or they, are back.
  $effect(() => {
    if (!$chatOnScreen || !$pageInFront) return;
    if ($activeDmUserId === null) {
      // Another channel looked at in the pane: ours is behind it, unread
      if ($isPreviewing) return;
      const channel = $channels.find(
        (c) => c.channel_id === ($activeTextChannelId ?? $currentChannelId),
      );
      if (!channel) return;
      clearChannelUnread($serverAddress, channel.name);
      void withdrawNotification({ server: $serverAddress, kind: "channel", name: channel.name });
    } else if ($serverAddress) {
      // Back on a server whose DM was left open: what arrived there meanwhile
      // counted as unread (chat.ts addDmMessage), and it is on screen now.
      const peer = $activeDmUserId;
      const server = $serverAddress;
      if ($activeDmUsername) void withdrawNotification({ server, kind: "dm", name: $activeDmUsername });
      dmConversations.of(server).update((cs) => {
        const read = cs.find((c) => c.user_id === peer && c.unread > 0);
        if (!read) return cs;
        markRead(dmKey(server, read.username));
        return cs.map((c) => (c === read ? { ...c, unread: 0 } : c));
      });
    }
  });

  // Android: start/stop foreground voice service when joining/leaving voice,
  // on whichever server — the service is the call's. Only when the call or
  // its channel's name changes: the voice store changes with every roster
  // and share update, and each start re-applies the call's audio route (D1-07).
  const voiceServiceName = $derived(
    $voiceState === "connected" && $voice !== null ? $voiceChannel?.name || "voice channel" : null,
  );
  let serviceUp: CallService | null = null;
  $effect(() => {
    if (!$isMobile) return;
    const bridge = (window as any).__VoIPC;
    if (!bridge) return;

    let timer: ReturnType<typeof setTimeout> | null = null;

    const name = voiceServiceName;
    const call = name !== null && $voiceServer !== null ? { server: $voiceServer, name } : null;
    // The connection only counts with no call: another server's drop must not start it again.
    // Its state by `peek`: just after the drop the view of them all has not got it yet
    if (!call) void [$connectionStates, $reconnects];
    // A drop too long ago for the call to be rejoined ends it here, while the tries go on
    const state =
      call || !serviceUp || get(reconnectInfo.peek(serviceUp.server)).late
        ? undefined
        : get(connectionState.peek(serviceUp.server));
    const was = serviceUp;
    serviceUp = callService(was, call, state);
    if (name !== null) {
      timer = setTimeout(() => {
        bridge.startVoiceService(name);
      }, 300);
    } else if (serviceUp) {
      if (!was?.lost) bridge.voiceReconnecting();
      if (state === "connected") {
        timer = setTimeout(() => {
          serviceUp = null;
          bridge.stopVoiceService();
        }, REJOIN_MS);
      }
    } else {
      bridge.stopVoiceService();
    }

    return () => { if (timer) clearTimeout(timer); };
  });

  // Svelte calls the cleanup only when onMount returns it synchronously
  onMount(() => {
    const cleanup = (async () => {
    // Messages with a destruction timer go when their moment comes, whether or
    // not anybody is looking at them. One sweep for the whole app.
    startExpirySweep();
    if (!isWeb) {
      void import("@tauri-apps/api/window")
        .then(({ getCurrentWindow }) =>
          getCurrentWindow().onFocusChanged(({ payload }) => {
            setWindowFocused(payload);
          }),
        )
        .catch(() => {});
    }
    // The apps decode a watched share and the camera tiles in this WebView where the app says
    // its host's WebView does that well and safely (1.13 Android, D1; 1.17 the desktop, row 2.6);
    // elsewhere the native decoder's JPEG pictures show them
    if (!isWeb) void offerWebViewDecoding();
    // ...and the file cache follows what the chat still refers to
    const stopFileRetain = startFileRetain();
    // A reload, or a window closed under us: the debounced chat save goes now
    window.addEventListener("beforeunload", () => {
      void flushChatSave();
      flushMarks();
    });
    // What a key job may cost, and what asking and answering may: the backend asks only on this
    const sayMetered = () => {
      void invoke("set_metered", { metered: metered() }).catch(() => {});
      networkChanged(() => [...get(connectionStates).keys()]);
    };
    sayMetered();
    (navigator as { connection?: EventTarget }).connection?.addEventListener?.("change", sayMetered);
    // A file dropped where nothing takes it (the member list, a chat that
    // cannot send files) must not open in the window in place of the app:
    // the desktop page sees drops itself since 1.3 (R3-07). A chat that takes
    // it has staged it already, below this.
    window.addEventListener("dragover", (e) => {
      if (!e.dataTransfer?.types.includes("Files")) return;
      if (!e.defaultPrevented) e.dataTransfer.dropEffect = "none";
      e.preventDefault();
    });
    window.addEventListener("drop", (e) => {
      if (e.dataTransfer?.types.includes("Files")) e.preventDefault();
    });

    // Invite link in the URL fragment (web client): keep it, then drop it from
    // the address bar so it is neither kept in history nor re-applied on reload
    if (window.location.hash.length > 1) {
      // For the server that served this page, which is the one the link names:
      // with several open, "whichever is on screen" could be another one.
      const inv = parseInviteFragment(window.location.hash);
      const join = parseJoinFragment(window.location.hash);
      if (join) {
        pendingJoin.set({
          code: join.code,
          host: window.location.hostname.replace(/^\[|\]$/g, ""),
          port: Number(window.location.port) || 443,
        });
      }
      if (inv) {
        pendingInvite.set({
          ...inv,
          server: serverId(window.location.hostname, Number(window.location.port) || 443),
        });
      }
      history.replaceState(null, "", window.location.pathname + window.location.search);
    }

    // Connections the backend still holds belong to a page that is gone — a
    // reload, or Android recreating the activity — and this one cannot see
    // them, let alone close them. It starts from none.
    await invoke("disconnect_all").catch(() => {});

    // Load persisted config and hydrate all stores
    try {
      const config = await invoke<AppConfig>("load_config");
      pttKey.set(config.ptt_key);
      pttHoldMode.set(config.ptt_hold_mode);
      volume.set(config.volume);
      voiceMode.set(config.voice_mode as any);
      vadThreshold.set(config.vad_threshold_db);
      noiseSuppression.set(config.noise_suppression);
      isMuted.set(config.muted);
      isDeafened.set(config.deafened);
      soundSettings.set(config.sounds);
      autoConnect.set(config.auto_connect);
      savedServers.set(config.saved_servers ?? []);
      inputGain.set(config.input_gain ?? 1.0);
      muteKey.set(config.mute_key ?? "");
      deafenKey.set(config.deafen_key ?? "");
      chatHistoryDisabled.set(config.chat_history_disabled ?? false);
      shareChannelHistory.set(config.share_channel_history ?? false);
      helpHoldKeys.set(config.help_hold_keys ?? true);
      if (config.share_off_notice) {
        addNotification("Sharing with newcomers is off now, until you turn it on: it used to start on. Settings → Privacy & data.", "info", 15000);
        invoke("set_config_bool", { key: "share_off_notice", value: false }).catch(() => {});
      }
      maxConversations.set(config.max_conversations ?? MAX_CONVERSATIONS);
      screenShareCodec.set(config.screen_share_codec ?? "h264");
      spatialAudio.set(config.spatial_audio ?? true);
      screenAudioSpatial.set(config.screen_audio_spatial ?? true);
      audioSetupVersion.set(config.audio_setup_version ?? 0);
      // Layout, palette, panel sizes. One blob rather than a field each — see
      // the `ui_prefs` field in config.rs for why this one is allowed to be.
      hydrateUiPrefs(config.ui_prefs);
      // Our own lane, as the backend has already seeded it from the same file
      micLane.set(
        cleanLane({
          effect: config.mic_effect ?? "none",
          muffle: config.mic_muffle ?? 0,
          reverb: config.mic_reverb ?? 0,
          water: config.mic_water ?? 0,
        }),
      );
      if (config.input_device) inputDevice.set(config.input_device);
      if (config.output_device) outputDevice.set(config.output_device);
      rememberConnection.set(config.remember_connection);
      if (config.remember_connection) {
        // A build-time default (VITE_DEFAULT_SERVER) fills in for a config
        // written before there was one.
        lastHost.set(config.last_host ?? defaultServer().host);
        lastPort.set(config.last_port ?? defaultServer().port);
        lastUsername.set(config.last_username ?? "");
        lastAcceptSelfSigned.set(config.last_accept_self_signed ?? false);
      }

      // Schedule auto-connect — will trigger after chat history is unlocked.
      // Every server that was open, none after the last was closed.
      let list: SavedServer[] = withReloadServers(autoConnectList(config));
      if (list.length > 0) pendingAutoConnect = list;
    } catch (e) {
      console.error("Failed to load config:", e);
    } finally {
      // Render even if the config could not be read: the defaults are a working
      // app, and a window that never paints is not. Saving stays blocked.
      uiPrefsReady.set(true);
    }
    void askAboutCrash();

    // Listen for events from the backend. Everything one connection says
    // arrives through `listenServer` with the server it came from, and is
    // written to that server's stores — never to "whichever server is on
    // screen", which is another server as often as not. What only makes sense
    // for the call (sounds, the room, shares) is judged against the server
    // carrying voice. The rest — the game SDK, audio devices, the keys — is
    // the app's, and arrives bare.

    const unlisteners = [
      ...listenTable(connectionListeners),
      ...listenTable(filesListeners),
      ...listenTable(rosterListeners),
      ...listenTable(channelsListeners),
      ...listenTable(profilesListeners),
      ...listenTable(moderationListeners),
      ...listenTable(e2eListeners),
      // Group-key status lines (protocol 26)
      ...listenTable(gkListeners),
      ...listenTable(messagingListeners),
      ...listenTable(invitesListeners),
      ...listenTable(shareListeners),
      ...listenTable(cameraListeners),
      ...listenAppTable(messagingAppListeners),
      ...listenAppTable(shareAppListeners),
      ...listenAppTable(sdkAppListeners),
      ...listenAppTable(voiceAppListeners),
      ...listenAppTable(lifecycleAppListeners),
      ...listenAppTable(pageShownAppListeners),
      ...listenAppTable(storageTroubleAppListeners),
    ];
    void initUpdates();
    void askStorageTrouble();
    void onNotificationClick(({ server, kind, name }) => {
      if (get(openServers).includes(server)) openPlace(server, kind, name);
    });

    // Periodic ping for latency measurement, on every server that is up
    const pingInterval = setInterval(() => {
      for (const server of get(openServers)) {
        if (get(connectionState.peek(server)) === "connected") {
          invoke("ping", { server }).catch(() => {});
        }
      }
    }, 5000);

    // Poll screen audio + video stats every 500ms, while a share is being
    // sent or watched: four calls a second for the length of every call, with
    // nothing to show for them, was battery on a phone for nothing
    let lastSendCount = 0;
    let lastRecvCount = 0;
    const statsInterval = setInterval(() => {
      if ($voiceState === "connected" && ($isSharingScreen || $watchingUserId !== null)) {
        invoke<[number, number]>("get_screen_audio_status")
          .then(([sendCount, recvCount]) => {
            screenAudioSending.set(sendCount !== lastSendCount);
            screenAudioReceiving.set(recvCount !== lastRecvCount);
            lastSendCount = sendCount;
            lastRecvCount = recvCount;
          })
          .catch(() => {});
        // What the share's stats show (stores/share-stats.ts)
        sampleShareStats($watchingUserId);
      } else {
        // Nothing shared or watched: the audio flags must not stay lit from
        // the share that just ended until the next one starts
        screenAudioSending.set(false);
        screenAudioReceiving.set(false);
        clearShareStats();
      }
    }, 500);

    return () => {
      clearInterval(pingInterval);
      clearInterval(statsInterval);
      stopFileRetain();
      unlisteners.forEach((p) => p.then((unlisten) => unlisten()));
    };
    })();
    return () => void cleanup.then((c) => c());
  });
</script>

<!-- The dialogs and the layout each in a boundary: an error in one leaves the other, the talk key
     and the toasts working. The dialogs of a call or a server stand below the layout. -->
<svelte:boundary onerror={drawingFailed}>
{#snippet failed(error, reset)}<FailedPane {error} again={() => closeFailedDialogs(reset)} label="Close it" />{/snippet}
<!-- Both wait for the config, which says whether there is history to unlock
     and what to fill in: before it, a start with history off flashed "Set up
     chat history", and the connect dialog showed empty fields first -->
{#if $uiPrefsReady && !$chatUnlocked && !$chatHistoryDisabled && !$chatHistoryLater}
  <ChatHistorySetup />
{/if}

<!-- Up by itself while no server is on screen, and from the rail's "+". A
     server that is connecting or reconnecting says so in its own pane
     (ReconnectOverlay, mounted by each shell), not here. -->
{#if $uiPrefsReady && ($showConnectDialog || !$serverAddress)}
  <ConnectDialog />
{/if}

<!-- Audio, once, while they are still in no voice channel, where the
     microphone is off anyway. After Connect on purpose: that click is the
     browser gesture the audio graph needs, and it is the moment the user is
     expecting to be asked things. A device that has since vanished re-opens
     just its own step. -->
{#if showAudioSetup}
  <AudioSetup only={audioSetupOnly} onclose={closeAudioSetup} />
{/if}

{#if showLayoutSetup}
  <LayoutSetup onclose={closeLayoutSetup} />
{/if}
</svelte:boundary>

<!-- Push-to-talk, Ctrl+M/Ctrl+D, the tray's toggles and the voice-activation
     polling. Mounted here rather than inside a layout on purpose: a layout is a
     subtree that gets destroyed and rebuilt when it is switched, and doing that
     to the key handlers mid-call would either lose push-to-talk or leave two
     copies racing each other. -->
<VoiceKeys />

<!-- The layout itself. Both shells read the same stores; App.svelte stays
     the event bus and the modal stack above them. -->
<svelte:boundary onerror={drawingFailed}>
{#snippet failed(error, reset)}<FailedPane {error} again={reset} label="Show it again" />{/snippet}
{#if $uiPrefsReady}
  {#if $uiLayout === "stage"}
    <StageShell onopensettings={() => (showSettings = true)} />
  {:else}
    <ModernShell onopensettings={() => (showSettings = true)} />
  {/if}
{/if}
</svelte:boundary>

<svelte:boundary onerror={drawingFailed}>
{#snippet failed(error, reset)}<FailedPane {error} again={() => closeFailedDialogs(reset)} label="Close it" />{/snippet}

{#if showSettings}
  <SettingsPanel onclose={() => (showSettings = false)} />
{/if}

{#if !$isMobile && $showSourcePicker}
  <ScreenShareSourcePicker />
{/if}

<!-- The member menu and the channel dialogs, shared by every list there is. -->
<UserContextMenu />

<!-- Our own share, small, where no call view is on screen: one shows it as a tile -->
{#if $isSharingScreen && $uiPrefs.share_preview && !$callViewShown && !showSettings}
  <SharePreview />
{/if}
<ChannelDialogs />
<AccountPrompts />
<AdminDialogs />

<ConfirmDialog />
<!-- The browser paused the call's sound: a click turns it back on (web only) -->
<AudioResumeBanner />
<PerfCheckInvite />
<InvitePopup />
<PokePopup />
</svelte:boundary>

{#if $tellDeveloper !== null}
  <ProblemReportDialog about={$tellDeveloper} onclose={() => tellDeveloper.set(null)} />
{/if}
<Toast />

