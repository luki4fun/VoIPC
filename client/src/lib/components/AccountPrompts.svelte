<script lang="ts">
  import { filePick } from "../actions/file-pick.js";
  import { dialog } from "../actions/dialog.js";
  // The dialogs a relay account needs: the code a sign-in waits for, a new
  // account's recovery key (shown once), setting up the authenticator app
  // (when a role needs it, or when chosen), the recovery codes that come with
  // it, the one question about keeping copies on the server (the first-connect
  // setup), and the account panel. Listens for the account events both
  // backends emit itself, so App.svelte only mounts it.

  import { onDestroy, onMount, tick } from "svelte";
  import { get } from "svelte/store";
  import { invoke } from "@tauri-apps/api/core";
  import type { UnlistenFn } from "@tauri-apps/api/event";
  import { listenServer, fromServer } from "../connect.js";
  import {
    account,
    accountAt,
    accountHex,
    accountPrompt,
    armsSlowly,
    closePrompt,
    codesTurnedOn,
    dropPair,
    forgetWords,
    keyTaken,
    lookedAt,
    lookOver,
    pairCodeCame,
    providerDone,
    providerFlowOf,
    providerPage,
    providerRefused,
    providerStarted,
    refusedKeys,
    relayAccounts,
    shareRight,
    setupRefused,
    setupSent,
    showPrompt,
    stepAnswered,
    stepSent,
    type AccountPrompt,
  } from "../stores/account.js";
  import { confirmAction } from "../stores/confirm.js";
  import { privilegeLabel } from "../scopes.js";
  import { applyChannelEvent, applyStoredDmEvent, fileStoredDm } from "../stores/chat.js";
  import { chatUnlocked, joinedTextChannelIds } from "../stores/chat-state.js";
  import { decideLegacyHistory } from "../stores/chat-legacy.js";
  import { loadBrowserMarks, noteReadUpto, releaseBrowserMarks } from "../stores/chat-save.js";
  import { purgeWritten } from "../stores/chat-purge.js";
  import { setHistoryScope } from "../stores/history-scope.js";
  import { answered, noteAwayNews } from "../stores/away-news.js";
  import { onAccountBlocks } from "../stores/blocks.js";
  import { channels, currentChannelId } from "../stores/channels.js";
  import { shareChannelHistory } from "../stores/settings.js";
  import { channelRosters, currentRosterOf, onlineById } from "../stores/rosters.js";
  import { users } from "../stores/users.js";
  import { isWeb } from "../stores/platform.js";
  import { chatEvent, expiryFor } from "../chat-rules.js";
  import { liveIdOf } from "../dm-rules.js";
  import { dmMessageTtl, hideCheck, managesChannel } from "../stores/channel-ui.js";
  import { userId } from "../stores/connection.js";
  import { addNotification } from "../stores/notifications.js";
  import { PASSWORD_FIRST, PROVE_FIRST, community, moves, newRecoveryKey } from "../relay-rules.js";
  import { makeProfilePicture } from "../image-prep.js";
  import { askProfile, profiles, setDisplayName, setProfilePicture } from "../stores/profiles.js";
  import { saysItsOwnRefusal } from "../stores/imported.js";
  import { shortName } from "../username.js";
  import { olderRelay } from "../stores/relay.js";
  import type { AccountInfo, RelayAccounts } from "../types.js";

  let code = $state("");
  let oldPassword = $state("");
  let newPassword = $state("");
  let newPassword2 = $state("");
  /** The account name, typed again to delete it. */
  let confirmName = $state("");
  let useRecovery = $state(false);
  let error = $state("");
  let busy = $state(false);
  /** The name to take, at a provider's first sign-in. */
  let providerName = $state("");
  /** The recovery key, typed at a provider's sign-in. */
  let recoveryText = $state("");
  /** "First time here" was asked for, and the warning under it is on screen. */
  let claimAsked = $state(false);
  /** This device remembers the account a provider named: its own key signs it in, and nothing
   *  else is needed (rc.2 device run: it was asked to unlock as a new device). */
  let rememberedHere = $state(false);
  /** What the relay offers and this account has linked (`ProviderList`). */
  let providers = $state<{ offered: string[]; linked: { kind: string; name: string }[]; hasPassword: boolean } | null>(null);
  /** A linked provider can prove it's them, once the relay asks that before it turns codes on. */
  const provable = $derived(error === PROVE_FIRST ? [...new Set<string>(providers?.linked.map((l) => l.kind))] : []);
  /** The setup a proof took off the screen. It comes back after: the key is in their app by then. */
  let setupToProve: Extract<AccountPrompt, { kind: "totp-setup" }> | null = null;
  /** The provider flow `setupToProve` waits on. */
  let setupFlow = 0;
  /** The relay wants the password for the setup on screen. */
  let passwordFirst = $state(false);
  /** Whether that setup asks for it: always where this device signed in with its own key. */
  const setupPassword = $derived(providers?.hasPassword !== false && (passwordFirst || !!$account?.remembered));
  let qr = $state("");
  let copied = $state(false);
  /** Whether this prompt's yes is live (`armsSlowly`). */
  let armed = $state(false);
  let wasPairAsk = false;
  // On every change of the prompt object, whatever its kind: a double click on the
  // last prompt's button must not land here.
  $effect(() => {
    const p = $accountPrompt;
    armed = false;
    // A code typed before a wrong one, or at another prompt, is no answer here,
    // and one typed here is no answer at what waited behind it
    if (p?.kind === "pair-ask" || wasPairAsk) code = "";
    wasPairAsk = p?.kind === "pair-ask";
    if (!armsSlowly(p)) return;
    const timer = setTimeout(() => (armed = true), 1500);
    return () => clearTimeout(timer);
  });
  /** The dialog's box, which stays when one prompt takes over from another. */
  let box = $state<HTMLElement>();
  let kindShown: string | undefined;
  // The focused button goes with the old prompt and the focus falls to the page, where
  // Escape never arrives: actions/dialog.ts listens on the box. In a microtask, as the new
  // prompt's own autofocus keeps the focus it took. A new box has dialog.ts to do this.
  $effect(() => {
    const kind = $accountPrompt?.kind;
    if (kind && kindShown && kind !== kindShown) {
      queueMicrotask(() => {
        if (box && !box.contains(document.activeElement)) (box.querySelector<HTMLElement>("[autofocus]") ?? box).focus();
      });
    }
    kindShown = kind;
  });

  /** The relay's answer to a new recovery key, come before the key was handed back. The key is
   *  shown once it is in force (`RecoveryKeyChanged`), or once no answer can come (`cut`). */
  let keyAnswered: { server: string; changed: boolean } | null = null;

  function showNewKey(server: string, key: string) {
    keyAnswered = null;
    reset();
    showPrompt({ kind: "recovery", server, key, renewed: true });
  }

  /** The servers whose question about copies waits for the dialogs that
   *  came first (recovery key, codes) to be out of the way. */
  const cloudNext: string[] = [];
  let cloudChoice = $state(false);
  let shareChoice = $state(false);
  /** Whether the switch counts on each server: no box where it does not. */
  const shareRights = shareRight.all();

  function askCloud(server: string) {
    if (!get(relayAccounts.peek(server))?.cloud || !get(account.peek(server))) return;
    if (get(accountPrompt)) {
      if (!cloudNext.includes(server)) cloudNext.push(server);
      return;
    }
    reset();
    cloudChoice = get(account.peek(server))?.cloud ?? false;
    shareChoice = get(shareChannelHistory);
    showPrompt({ kind: "cloud", server, cloud: cloudChoice, share: shareChoice });
  }

  $effect(() => {
    const server = !$accountPrompt && cloudNext.shift();
    if (server) askCloud(server);
  });

  /** One consent, two ways: answering newcomers' requests for chat, and
   *  handing them our older keys in a channel's log. */
  function setShare(enabled: boolean) {
    shareChannelHistory.set(enabled);
    invoke("set_config_bool", { key: "share_channel_history", value: enabled }).catch((e) =>
      addNotification(`Failed to save setting: ${e}`, "error"),
    );
    invoke("set_history_sharing", { enabled }).catch(() => {});
  }

  /** The logs of the channels we are in now: kept from here on. */
  function enterLogs(server: string) {
    const here = new Set([get(currentChannelId.peek(server)), ...get(joinedTextChannelIds.peek(server))]);
    for (const ch of get(channels.peek(server))) {
      if (ch.log && here.has(ch.channel_id)) invoke("account_enter", { server, conv: ch.log }).catch(() => {});
    }
  }

  async function submitCloud(server: string, keep: boolean) {
    busy = true;
    error = "";
    try {
      await invoke("account_set_prefs", { server, prefs: { cloud: keep, asked: true } });
      account.of(server).update((a) => (a ? { ...a, cloud: keep } : a));
      // A box that was not there cannot change a switch shared with every server
      if (get(shareRight.peek(server)) && shareChoice !== get(shareChannelHistory)) setShare(shareChoice);
      if (keep) enterLogs(server);
      closePrompt();
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  function reset() {
    // What is being typed at the old device's question stays: nothing else replaces it
    if (get(accountPrompt)?.kind !== "pair-ask") code = "";
    oldPassword = "";
    newPassword = "";
    newPassword2 = "";
    confirmName = "";
    useRecovery = false;
    error = "";
    passwordFirst = false;
    busy = false;
    qr = "";
    copied = false;
  }

  function askTotpSetup(server: string) {
    invoke("account_request", { server, request: "TotpSetup" }).catch((e) =>
      addNotification(`${fromServer(server)}could not start two-factor setup: ${e}`, "warning"),
    );
  }

  const unlisten: Promise<UnlistenFn>[] = [];
  onMount(() => {
    unlisten.push(
      listenServer<RelayAccounts>("relay-accounts", (server, data) => relayAccounts.of(server).set(data)),
      listenServer<{ may: boolean }>("share-right", (server, data) => shareRight.of(server).set(data.may)),
      listenServer<{
        name: string;
        relay_id: string;
        info: AccountInfo;
        recovery: string | null;
        prefs: { cloud: boolean; asked: boolean };
        blocks?: [string, string][];
        remembered: boolean;
      }>(
        "account-signed-in",
        (server, d) => {
          account.of(server).set({ name: d.name, relayId: d.relay_id, info: d.info, cloud: d.prefs.cloud, remembered: d.remembered });
          if (d.remembered) keyTaken(server, d.name);
          // Its own history from here on, before anything of it is filed (1.12)
          setHistoryScope(server, accountHex(d.info.id));
          onAccountBlocks(server, d.blocks);
          const waiting = get(accountPrompt);
          if (waiting?.kind === "pair-wait" && waiting.server === server) closePrompt(waiting);
          // Before the log is read: what was cleared must not come back with it
          loadBrowserMarks(server, d.name);
          void decideLegacyHistory(server, { name: d.name, hex: accountHex(d.info.id) });
          // The second factor a role needs is asked for by the backend once the
          // connection is listed (account.rs after_connect); its setup waits
          // behind the recovery key, which nothing replaces.
          if (d.recovery) {
            reset();
            showPrompt({ kind: "recovery", server, key: d.recovery });
          }
          // The first-connect setup's question, once per account, after the
          // recovery key (which waits for nothing).
          if (!d.prefs.asked) askCloud(server);
        },
      ),
      listenServer<{ blocks: [string, string][] }>("account-blocks", (server, d) => onAccountBlocks(server, d.blocks)),
      listenServer<boolean>("account-need-totp", (server, retry) => {
        reset();
        showPrompt({ kind: "totp", server, retry });
      }),
      listenServer<{ suggestion: string; problem: string }>("account-provider-signup", (server, d) => {
        reset();
        providerName = d.suggestion;
        showPrompt({ kind: "provider-name", server, suggestion: d.suggestion, problem: d.problem });
      }),
      listenServer<{ name: string; claim: boolean; has_password: boolean; problem: string; known_as: string }>("account-provider-choice", (server, d) => {
        const now = get(accountPrompt);
        if (now?.kind === "pair-wait" && now.server === server) closePrompt(now);
        reset();
        recoveryText = "";
        claimAsked = false;
        rememberedHere = false;
        if (!d.claim) {
          const want = d.name.toLowerCase();
          void invoke<{ server: string; name: string }[]>("account_devices")
            .then(async (list) => {
              if (get(refusedKeys).has(accountAt(server, want))) return;
              rememberedHere = list.some((x) => x.server === server && x.name === want);
              // It takes the focus from the recovery key's field, which has it by then: on a
              // phone that field's keyboard covered the dialog (rc.3 device recheck)
              if (rememberedHere) {
                await tick();
                document.querySelector<HTMLButtonElement>(".provider-device")?.focus();
              }
            })
            .catch(() => {});
        }
        showPrompt({ kind: "provider-choice", server, name: d.name, claim: d.claim, hasPassword: d.has_password, problem: d.problem, knownAs: d.known_as });
      }),
      // A first vault's key, before anything of it leaves this device.
      listenServer<{ key: string }>("account-provider-key", (server, d) => {
        reset();
        showPrompt({ kind: "provider-key", server, key: d.key });
      }),
      // This device, which asked: the code to type on the other one.
      listenServer<string>("account-pair-code", pairCodeCame),
      // This device again: the other one's answer opens, and nothing opens without this yes.
      listenServer<{ code: string; known_as: string }>("account-pair-same", (server, d) => {
        showPrompt({ kind: "pair-same", server, code: d.code, knownAs: d.known_as });
      }),
      // Another device asks this one: nothing leaves before the person agrees to look.
      listenServer<{ pair: number }>("account-pair-look", (server, d) => {
        showPrompt({ kind: "pair-look", server, pair: d.pair });
      }),
      // They agreed, and the new device's code is what opens the rest.
      listenServer<{ pair: number; left: number; retry: boolean }>("account-pair-ask", (server, d) => {
        showPrompt({ kind: "pair-ask", server, pair: d.pair, left: d.left, retry: d.retry });
      }),
      listenServer<{ pair: number; looked?: boolean; typing?: boolean; wrong?: boolean; handed?: boolean }>("account-pair-ended", (server, d) => {
        dropPair(server, d.pair);
        lookOver(server);
        if (d.looked) {
          addNotification(`${fromServer(server)}the new device went away before showing a code. If that was not you, someone may be trying codes.`, "warning", 0);
        } else if (d.typing) {
          addNotification(`${fromServer(server)}the request for your key ended before your code went in, so nothing was handed over. If a new device now asks whether you typed the code, say no.`, "warning", 0);
        } else if (d.wrong) {
          addNotification(`${fromServer(server)}that was not the code the new device showed, so nothing was handed over. Someone may be in between, or one app needs an update.`, "error", 0);
        } else if (d.handed) {
          // Until they dismiss it: the new device asks about this very sentence
          addNotification(`${fromServer(server)}the code was right. The new device has the key, and if it goes on, this one signs out here.`, "info", 0);
        }
      }),
      listenServer<unknown>("account-pair-limit", (server) => {
        addNotification(`${fromServer(server)}more requests for the key to your messages came, and are being refused for now. If that is not you, change your provider account's password.`, "warning", 0);
      }),
      listenServer<unknown>("account-reply", (server, reply) => onReply(server, reply)),
      // In place of `DeviceAdded`, from a browser that could not store the key
      listenServer<unknown>("device-not-kept", (server) => {
        addNotification(
          `${fromServer(server)}you are signed in until you close this page: this browser could not store the sign-in. Its storage may be full, or blocked for this page.`,
          "warning",
          0,
        );
      }),
      // The stored log of a direct conversation: what was written while one of us was away.
      listenServer<{
        peer_name: string;
        peer_account: string;
        from_me: boolean;
        message_id: string | null;
        content: string;
        ttl_secs: number | null;
        timestamp: number;
        server_at?: number;
        reply_to?: string | null;
        thread?: string | null;
        file?: unknown;
        fwd?: unknown;
        replay?: boolean;
      }>("stored-dm", (server, m) => {
        const me = get(account.peek(server));
        if (!me) return;
        askProfile(server, m.peer_account);
        const news = fileStoredDm(
          server,
          m,
          { name: me.name, account: accountHex(me.info.id) },
          expiryFor(m.timestamp, m.ttl_secs ?? undefined, dmMessageTtl(server, m.peer_name)),
          liveIdOf(m.peer_name, get(users.peek(server)), get(channelRosters.peek(server))),
        );
        const place = { server, kind: "dm" as const, name: m.peer_name };
        if (news === "news" && m.peer_name) noteAwayNews(place, m.peer_name, m.message_id);
        else if (news === "own") answered(place);
      }),
      // A read's posts are filed (they came before this): its cursors may go to disk with them
      listenServer<{ gen: number }>("log-read-upto", (_server, d) => noteReadUpto(d.gen)),
      // A tombstone: its writer deleted what they wrote there up to `before`.
      listenServer<{ conv: string; name: string; account: string; from_me: boolean; before: number }>("stored-purge", (server, t) => {
        const me = get(account.peek(server));
        if (!me) return;
        const writer = t.from_me ? accountHex(me.info.id) : t.account;
        // Members' copies of what they wrote carry no account, only this name
        const writerName = t.from_me ? me.name : t.name;
        const ch = get(channels.peek(server)).find((c) => c.log === t.conv);
        if (ch) purgeWritten(server, "channel", ch.name, writer, t.before, writerName);
        else if (t.conv.startsWith("d:")) purgeWritten(server, "dm", t.name, writer, t.before, writerName);
      }),
      // An edit, delete, reaction, pin or hide from a stored log, by its sender
      // (the other party of a direct one, or us). A pin counts only from a
      // manager the roster lists now: one whose sender is away is let go. A hide
      // goes by account, so it stands when its moderator has left.
      listenServer<{
        conv: string;
        name: string;
        account: string;
        from_me: boolean;
        content: string;
        timestamp: number;
        event: unknown;
      }>("stored-event", (server, t) => {
        const me = get(account.peek(server));
        const event = chatEvent(t.event);
        if (!me || !event) return;
        const self = get(userId.peek(server));
        const writer = t.from_me ? accountHex(me.info.id) : t.account;
        // Theirs only where the name is theirs: the relay's name for an account
        const ch = get(channels.peek(server)).find((c) => c.log === t.conv);
        const people = [...(ch ? currentRosterOf(server, ch.channel_id) : []), ...onlineById(server).values()];
        const online = t.from_me
          ? undefined
          : people.find((u) => u.username === t.name && !!u.account && accountHex(u.account) === t.account);
        const by = { user_id: t.from_me ? self : (online?.user_id ?? 0), username: t.from_me ? me.name : t.name, account: writer };
        const ev = { event, by, at: t.timestamp, content: t.content };
        if (ch) {
          const mayPin = event.kind === "pin" && (t.from_me || !!online) && managesChannel(server, ch.channel_id, by.user_id);
          const mayHide = event.kind === "hide" ? hideCheck(server, ch.channel_id, by) : undefined;
          applyChannelEvent(server, ch.name, ev, mayPin, mayHide);
        } else if (t.conv.startsWith("d:")) {
          applyStoredDmEvent(server, t.name || `account ${t.account.slice(0, 8)}`, ev);
        }
      }),
      listenServer<{ reason: string }>("stored-not-kept", (server, d) =>
        addNotification(`${fromServer(server)}not kept on the server: ${d.reason}`, "warning"),
      ),
      listenServer<{ reason: string }>("stored-not-read", (server, d) =>
        addNotification(`${fromServer(server)}kept messages could not be read: ${d.reason}`, "warning"),
      ),
      // A vault item this device will not use as the server holds it (and so
      // never saves over this session).
      listenServer<{ item: string; problem: string }>("vault-problem", (server, d) => {
        if (d.problem === "replaced") {
          addNotification(
            `${fromServer(server)}Security warning: another device published group keys for your account that your vault does not hold. Someone may have your account's keys: change your password, which signs out your other devices. If your account has no password (you sign in with a provider), ask the server's admin to reset your two-factor codes, which removes your remembered devices and signs you out. This device publishes new keys of its own.`,
            "error",
            0,
          );
          return;
        }
        if (d.problem === "withheld") {
          addNotification(
            `${fromServer(server)}Security warning: the server has not handed over the list of people's keys that you pinned. Until it does, direct messages, calls and history wait, and it may be keeping that list back on purpose.`,
            "error",
            0,
          );
          return;
        }
        const what =
          d.item === "item.pins"
            ? "the identities you pinned"
            : d.item === "item.logkey"
              ? "your key for kept messages"
              : d.item === "item.blocks"
                ? "the people you blocked"
                : "your account settings";
        const why =
          d.problem === "newer"
            ? "were saved by a newer VoIPC — update to use them"
            : d.problem === "older"
              ? "came back older than this device saw them. The server's owner may have restored a backup: ask them. If not, someone is rolling them back"
              : d.problem === "missing"
                ? "are missing, though this device saw them before: the server may be withholding them"
                : d.problem === "hidden"
                  ? "are kept in a way this server's older version cannot hand back"
                  : "could not be read";
        const warn = d.item === "item.pins" ? ". People you meet now are not checked against them." : ".";
        addNotification(`${fromServer(server)}Security warning: ${what} ${why}${warn}`, "error", 0);
      }),
    );
  });
  onDestroy(() => unlisten.forEach((u) => u.then((f) => f())));

  function onReply(server: string, reply: unknown) {
    const [tag, body] =
      typeof reply === "string" ? [reply, {}] : (Object.entries(reply as Record<string, any>)[0] ?? ["", {}]);
    const prompt = get(accountPrompt);
    switch (tag) {
      case "TotpSetup": {
        // A role's codes come first; the question waits for them.
        if (prompt?.kind === "cloud" && !cloudNext.includes(prompt.server)) cloudNext.unshift(prompt.server);
        reset();
        const why = get(account.peek(server))?.info.needs_2fa ? "required" : "chosen";
        showSetup({ kind: "totp-setup", server, secret: body.secret, uri: body.uri, sealed: body.sealed, why });
        break;
      }
      case "TotpEnabled":
        if (codesTurnedOn(server, body.recovery_codes)) reset();
        break;
      case "Providers":
        // Only for the panel that asked: another server's answer landing while this one is up
        // showed its rows and its password here, and steps then went without one (W2-9)
        if (server !== providersOf) break;
        providers = { offered: [...new Set<string>(body.offered)], linked: body.linked, hasPassword: body.has_password };
        break;
      case "ProviderBrowser":
        if (providerPage(server, body.url, body.code)) reset();
        break;
      case "ProviderDone": {
        const flow = providerFlowOf(server);
        if (!providerDone(server)) break;
        const now = get(accountPrompt);
        if (now?.kind === "provider-page" && now.server === server) closePrompt(now);
        reset();
        addNotification(
          body.link ? `${fromServer(server)}${body.kind} is linked to this account` : `${fromServer(server)}confirmed. Go on within a few minutes.`,
          "info",
        );
        listProviders(server);
        // A cut ended the proof it waited for: its setup, from that connection, goes too
        if (setupToProve?.server === server) {
          if (flow === setupFlow) backToSetup();
          else setupToProve = null;
        }
        break;
      }
      case "ProviderUnlinked":
        if (prompt?.kind === "provider-confirm" && prompt.server === server) closePrompt(prompt);
        reset();
        addNotification(`${fromServer(server)}${body.kind} is no longer linked`, "info");
        listProviders(server);
        break;
      case "Info": {
        const before = get(account.peek(server))?.info.needs_2fa;
        account.of(server).update((a) => (a ? { ...a, info: body as AccountInfo } : a));
        // A role arrived (the admin token's claim, a grant): it waits for codes.
        if ((body as AccountInfo).needs_2fa && !before && prompt?.kind !== "totp-setup") askTotpSetup(server);
        break;
      }
      case "LogPurged":
        addNotification(`${fromServer(server)}${body.entries} kept message${body.entries === 1 ? "" : "s"} deleted from the server`, "info");
        break;
      case "AccountDeleted": {
        stepAnswered(server, "delete");
        if (prompt?.kind === "delete" && prompt.server === server) closePrompt(prompt);
        reset();
        const name = get(account.peek(server))?.name ?? "";
        // Nothing of it is any use here now: the remembered device, the
        // server's account id (a new account there is another one)
        releaseBrowserMarks(server, false);
        invoke("forget_device", { server, name }).catch(() => {});
        invoke("forget_relay_id", { server }).catch(() => {});
        addNotification(`${fromServer(server)}account ${name} deleted`, "info");
        break;
      }
      case "PasswordChanged":
        stepAnswered(server, "password");
        if (prompt?.kind === "password" && prompt.server === server) closePrompt(prompt);
        reset();
        addNotification(`${fromServer(server)}password changed. Your other devices need the new one.`, "info");
        break;
      case "DeviceAdded":
        keyTaken(server, get(account.peek(server))?.name ?? "");
        // The app keeps it in the chat history file, and in memory only while that is not open
        if (isWeb || get(chatUnlocked)) addNotification(`${fromServer(server)}this device is remembered, no password next time`, "info");
        else addNotification(`${fromServer(server)}you are signed in until you close VoIPC. It can only remember this device with saved chat history: Settings, Privacy & data.`, "info", 10_000);
        break;
      case "RecoveryKeyChanged": {
        // The old key stopped working: this one must be seen, whatever is on screen
        const was = stepAnswered(server, "recovery-key");
        if (was?.step === "recovery-key") showNewKey(server, was.key);
        else if (prompt?.kind === "recovery-new" && prompt.server === server) keyAnswered = { server, changed: true };
        break;
      }
      case "Error":
        // The admin panel's own (admin-ui.ts)
        if (body.request === "Admin") break;
        if (saysItsOwnRefusal(body.request)) break;
        if (body.request === "RecoveryKeyNew" && !stepAnswered(server, "recovery-key")) keyAnswered = { server, changed: false };
        if (body.request === "PasswordChange") stepAnswered(server, "password");
        if (body.request === "DeleteAccount") stepAnswered(server, "delete");
        if (body.request === "TotpEnable") setupRefused(server);
        if (body.request === "ProviderStart") providerRefused(server);
        if (
          prompt &&
          prompt.server === server &&
          (prompt.kind === "totp-setup" ||
            (prompt.kind === "password" && body.request === "PasswordChange") ||
            (prompt.kind === "provider-confirm" && (body.request === "ProviderStart" || body.request === "ProviderUnlink")) ||
            (prompt.kind === "recovery-new" && body.request === "RecoveryKeyNew") ||
            (prompt.kind === "delete" && body.request === "DeleteAccount"))
        ) {
          error = body.reason;
          busy = false;
          if (prompt.kind === "totp-setup" && body.reason === PASSWORD_FIRST) {
            // Sent and still asked for: an account whose password signed in last before 1.12
            error = oldPassword
              ? "This server needs one sign-in with your password first. Press Later, open your account and press Forget, connect again with your password, then set up codes."
              : "Enter your password, then turn codes on.";
            passwordFirst = true;
          }
        } else {
          // The move refused for its connection asks the person to act: it stays until closed
          // (rc.3 device recheck: gone in 5 s, beside two other toasts)
          addNotification(`${fromServer(server)}${body.reason}`, "warning", body.request === "LoginKeySet" ? 0 : undefined);
        }
        break;
    }
  }

  /** The account panel's fields, from what the relay last said about us. */
  let displayName = $state("");
  const ownProfile = $derived($account ? $profiles.get(accountHex($account.info.id)) : undefined);
  const profilePicture = $derived(ownProfile?.picture ?? null);
  $effect(() => {
    const p = $accountPrompt;
    const me = p?.kind === "account" ? get(account.peek(p.server)) : null;
    if (p && me) askProfile(p.server, accountHex(me.info.id));
  });
  $effect(() => {
    displayName = ownProfile?.name ?? "";
  });

  async function forgetDevice(server: string) {
    const name = get(account.peek(server))?.name ?? "";
    // Null until the relay has said it, or from an older one: it has a password then
    const words = forgetWords(name, providers?.hasPassword !== false);
    if (words.ask && !(await confirmAction(words.ask))) return;
    releaseBrowserMarks(server, false);
    try {
      await invoke("forget_device", { server, name });
      addNotification(`${fromServer(server)}${words.done}`, "info");
    } catch (e) {
      addNotification(String(e), "warning");
    }
  }

  function saveDisplayName(server: string) {
    setDisplayName(server, displayName.trim() || null).catch((e) => addNotification(String(e), "warning"));
  }

  async function pickPicture(server: string, input: HTMLInputElement) {
    const file = input.files?.[0];
    input.value = "";
    if (!file) return;
    try {
      await setProfilePicture(server, await makeProfilePicture(new Uint8Array(await file.arrayBuffer())));
    } catch (e) {
      addNotification(`Could not use that picture: ${e instanceof Error ? e.message : e}`, "warning");
    }
  }

  function listProviders(server: string) {
    invoke("account_request", { server, request: "ProviderList" }).catch(() => {});
  }

  // What the account panel, the steps that ask for a password, and a setup that needs a proof
  // go by. An older relay never answers, and `null` then means a password.
  let providersOf = "";
  $effect(() => {
    const p = $accountPrompt;
    // Closed: the next time it opens it asks again, as after a reconnect
    if (!p) providersOf = "";
    if ((p?.kind !== "account" && p?.kind !== "totp-setup") || p.server === providersOf) return;
    providersOf = p.server;
    providers = null;
    listProviders(p.server);
  });

  /** The person's answer at a provider's sign-in. The prompt goes first: a
   *  wrong recovery key, a refused pairing or a taken name brings it back. */
  async function answerProvider(server: string, answer: Record<string, unknown>) {
    try {
      await invoke("account_provider_answer", { server, answer });
    } catch (e) {
      error = String(e);
    }
  }

  function chooseProvider(answer: Record<string, unknown>) {
    const p = get(accountPrompt);
    if (!p || p.kind !== "provider-choice") return;
    closePrompt(p);
    if (answer.kind === "pair") showPrompt({ kind: "pair-wait", server: p.server, code: "" });
    void answerProvider(p.server, answer);
  }

  function submitProviderName() {
    const p = get(accountPrompt);
    if (!p || p.kind !== "provider-name" || !providerName.trim()) return;
    closePrompt(p);
    void answerProvider(p.server, { kind: "name", name: providerName.trim() });
  }

  function cancelProvider() {
    const p = get(accountPrompt);
    if (p) invoke("account_cancel", { server: p.server }).catch(() => {});
    closePrompt();
  }

  /** "First time here", with the key on screen and written down: the claim goes. */
  function keySaved() {
    const p = get(accountPrompt);
    if (!p || p.kind !== "provider-key") return;
    closePrompt(p);
    void answerProvider(p.server, { kind: "keysaved" });
  }

  function answerSame(yes: boolean) {
    const p = get(accountPrompt);
    if (!p || p.kind !== "pair-same") return;
    closePrompt(p);
    void answerProvider(p.server, { kind: "same", yes });
  }

  async function answerLook() {
    const p = get(accountPrompt);
    if (!p || p.kind !== "pair-look") return;
    closePrompt(p);
    lookedAt(p.server);
    await invoke("account_pair_look", { server: p.server, pair: p.pair }).catch((e) => addNotification(String(e), "warning"));
  }

  /** The session compares it, and answers `account-pair-ask` again or `account-pair-ended`. */
  async function answerPair() {
    const p = get(accountPrompt);
    if (!p || p.kind !== "pair-ask" || !/^\d{6}$/.test(code.trim())) return;
    await invoke("account_pair_answer", { server: p.server, pair: p.pair, code: code.trim() }).catch((e) =>
      addNotification(String(e), "warning"),
    );
  }

  async function declinePair() {
    const p = get(accountPrompt);
    if (!p || (p.kind !== "pair-look" && p.kind !== "pair-ask")) return;
    closePrompt(p);
    lookOver(p.server);
    await invoke("account_pair_decline", { server: p.server, pair: p.pair }).catch((e) => addNotification(String(e), "warning"));
  }

  /** A provider link, a proof with a provider, or an unlink. */
  async function runProvider(server: string, provider: string, action: "link" | "unlink" | "prove") {
    const codes = get(account.peek(server))?.info.totp_enabled ?? false;
    const needsPassword = action !== "prove" && providers?.hasPassword;
    error =
      needsPassword && !oldPassword ? "Enter your password."
      : action !== "prove" && codes && !code.trim() ? (useRecovery ? "Enter a recovery code." : "Enter the code from your authenticator app.")
      : "";
    if (error) return;
    busy = true;
    const proof = {
      server,
      provider,
      password: needsPassword ? oldPassword.normalize("NFC") : "",
      totp: codes && !useRecovery && code.trim() ? code.trim() : null,
      recovery: codes && useRecovery && code.trim() ? code.trim() : null,
    };
    try {
      // The answers come as account-reply (onReply)
      if (action === "unlink") await invoke("account_provider_unlink", proof);
      else {
        providerStarted(server);
        await invoke("account_provider_start", { ...proof, link: action === "link" });
      }
    } catch (e) {
      providerRefused(server);
      error = String(e);
      busy = false;
    }
  }

  async function submitTotp() {
    const p = get(accountPrompt);
    if (!p || p.kind !== "totp" || !code.trim()) return;
    busy = true;
    try {
      await invoke("account_totp", { server: p.server, code: code.trim(), recovery: useRecovery });
      closePrompt(p);
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  function cancelTotp() {
    const p = get(accountPrompt);
    if (p) invoke("account_cancel", { server: p.server }).catch(() => {});
    closePrompt();
  }

  function showSetup(p: Extract<AccountPrompt, { kind: "totp-setup" }>) {
    showPrompt(p);
    invoke<string>("qr_svg", { text: p.uri }).then((svg) => (qr = svg), () => (qr = ""));
  }

  function proveForSetup(p: Extract<AccountPrompt, { kind: "totp-setup" }>, provider: string) {
    setupToProve = p;
    void runProvider(p.server, provider, "prove");
    // Started before its first wait
    setupFlow = providerFlowOf(p.server);
  }

  function backToSetup() {
    const p = setupToProve;
    setupToProve = null;
    if (p) showSetup(p);
  }

  /** The provider's page, given up on: a setup it took the place of is still there. */
  function closeProviderPage() {
    closePrompt();
    backToSetup();
  }

  async function submitSetup() {
    const p = get(accountPrompt);
    if (!p || p.kind !== "totp-setup" || !/^\d{6}$/.test(code.trim())) {
      error = "Type the 6 digits the app shows.";
      return;
    }
    if (setupPassword && !oldPassword) {
      error = "Enter your password.";
      return;
    }
    busy = true;
    error = "";
    setupSent(p.server);
    try {
      await invoke("account_totp_enable", {
        server: p.server,
        sealed: p.sealed,
        code: code.trim(),
        password: setupPassword ? oldPassword.normalize("NFC") : "",
      });
    } catch (e) {
      setupRefused(p.server);
      error = String(e);
      busy = false;
    }
  }

  async function submitDelete() {
    const p = get(accountPrompt);
    if (!p || p.kind !== "delete") return;
    const server = p.server;
    if (p.what === "kept") {
      closePrompt(p);
      invoke("account_purge", { server, conv: null }).catch((e) => addNotification(`${fromServer(server)}${e}`, "error"));
      return;
    }
    const me = get(account.peek(server));
    const codes = me?.info.totp_enabled ?? false;
    error =
      confirmName.trim().toLowerCase() !== me?.name ? "Type the account's name to confirm."
      : !oldPassword && providers?.hasPassword !== false ? "Enter your password."
      : codes && !code.trim() ? (useRecovery ? "Enter a recovery code." : "Enter the code from your authenticator app.")
      : "";
    if (error) return;
    busy = true;
    stepSent(server, { step: "delete" });
    try {
      // The answer comes as account-reply (onReply)
      await invoke("account_delete", {
        server,
        password: oldPassword.normalize("NFC"),
        totp: codes && !useRecovery ? code.trim() : null,
        recovery: codes && useRecovery ? code.trim() : null,
      });
    } catch (e) {
      stepAnswered(server, "delete");
      error = String(e);
      busy = false;
    }
  }

  async function submitPassword() {
    const p = get(accountPrompt);
    if (!p || p.kind !== "password") return;
    // One spelling of the password on every device: the keys come from its bytes.
    const [old, next] = [oldPassword.normalize("NFC"), newPassword.normalize("NFC")];
    const codes = get(account.peek(p.server))?.info.totp_enabled ?? false;
    error =
      !old ? "Enter your current password."
      : [...next].length < 10 ? "Use a new password of at least 10 characters."
      : next !== newPassword2.normalize("NFC") ? "The new passwords do not match."
      : codes && !code.trim() ? (useRecovery ? "Enter a recovery code." : "Enter the code from your authenticator app.")
      : "";
    if (error) return;
    busy = true;
    stepSent(p.server, { step: "password" });
    try {
      // The answer comes as account-reply (onReply)
      await invoke("account_password_change", {
        server: p.server,
        old,
        new: next,
        totp: codes && !useRecovery ? code.trim() : null,
        recovery: codes && useRecovery ? code.trim() : null,
      });
    } catch (e) {
      stepAnswered(p.server, "password");
      error = String(e);
      busy = false;
    }
  }

  async function submitRecoveryNew() {
    const p = get(accountPrompt);
    if (!p || p.kind !== "recovery-new") return;
    const codes = get(account.peek(p.server))?.info.totp_enabled ?? false;
    error =
      !oldPassword && providers?.hasPassword !== false ? "Enter your password."
      : codes && !code.trim() ? (useRecovery ? "Enter a recovery code." : "Enter the code from your authenticator app.")
      : "";
    if (error) return;
    busy = true;
    keyAnswered = null;
    try {
      // Held until the relay answers (onReply): a key it refused is no key
      const key = await invoke<string>("account_recovery_key_new", {
        server: p.server,
        password: oldPassword.normalize("NFC"),
        totp: codes && !useRecovery ? code.trim() : null,
        recovery: codes && useRecovery ? code.trim() : null,
      });
      const answered = keyAnswered as { server: string; changed: boolean } | null;
      if (answered?.server === p.server) {
        if (answered.changed) showNewKey(p.server, key);
      } else if (get(account.peek(p.server))) stepSent(p.server, { step: "recovery-key", key });
      // The connection went meanwhile, so no answer comes
      else showPrompt({ kind: "cut", server: p.server, step: "recovery-key", key });
    } catch (e) {
      error = String(e);
      busy = false;
    }
  }

  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      copied = true;
    } catch {
      copied = false;
    }
  }

  function closeRecovery() {
    closePrompt();
  }

  /** The step it is about had this dialog waiting, which the end of the connection took. */
  function closeCut() {
    reset();
    closePrompt();
  }

  /**
   * What Escape does: the prompt's own Cancel, Later or Done. Nothing for
   * the ones that need an answer (a key or codes to write down, the
   * keep-messages question), or while a request is on its way.
   */
  function escapeFor(kind: string): (() => void) | undefined {
    if (busy) return undefined;
    if (kind === "totp") return cancelTotp;
    if (["provider-name", "provider-choice", "provider-key", "pair-wait", "pair-same"].includes(kind)) return cancelProvider;
    if (kind === "provider-page") return closeProviderPage;
    if (["totp-setup", "safety", "account", "delete", "password", "recovery-new", "provider-confirm"].includes(kind)) return () => closePrompt();
    return undefined;
  }

  /** The privileges an account holds, by the names the group editor uses. */
  const privilegeNames = (scopes: string[]) =>
    scopes.map(privilegeLabel).join(", ");
</script>

{#if $accountPrompt}
  {@const p = $accountPrompt}
  <div class="overlay">
    <div class="dialog account-dialog" data-kind={p.kind} bind:this={box} use:dialog={{ onclose: escapeFor(p.kind) }}>
      {#if p.kind === "totp"}
        <h2>Two-factor code</h2>
        <p class="hint">
          {#if p.retry}That code was not right — try the next one.
          {:else}{fromServer(p.server)}enter the code from your authenticator app.{/if}
        </p>
        <div class="field">
          <label for="acct-code">{useRecovery ? "Recovery code" : "Code"}</label>
          <!-- svelte-ignore a11y_autofocus -->
          <input
            id="acct-code"
            type="text"
            inputmode={useRecovery ? "text" : "numeric"}
            autocomplete="one-time-code"
            autofocus
            bind:value={code}
            placeholder={useRecovery ? "abcd-efgh-jkmn" : "123456"}
            disabled={busy}
            onkeydown={(e) => e.key === "Enter" && submitTotp()}
          />
        </div>
        <button type="button" class="link" onclick={() => (useRecovery = !useRecovery)}>
          {useRecovery ? "Use a code from the app" : "Lost your phone? Use a recovery code"}
        </button>
        {#if error}<div class="error" role="alert">{error}</div>{/if}
        <div class="buttons">
          <button type="button" class="secondary" onclick={cancelTotp} disabled={busy}>Cancel</button>
          <button type="button" class="submit-btn btn btn-primary" onclick={submitTotp} disabled={busy || !code.trim()}>Sign in</button>
        </div>
      {:else if p.kind === "provider-name"}
        <h2>{fromServer(p.server)}Choose your name here</h2>
        <p class="hint">This is what people here see. It cannot be changed later.</p>
        <div class="field">
          <label for="acct-provider-name">Account name</label>
          <!-- svelte-ignore a11y_autofocus -->
          <input
            id="acct-provider-name"
            type="text"
            placeholder="a-z, 0-9, _ and -"
            maxlength={32}
            autofocus
            bind:value={providerName}
            onkeydown={(e) => e.key === "Enter" && submitProviderName()}
          />
        </div>
        {#if p.problem}<div class="error" role="alert">{p.problem}</div>{/if}
        <div class="buttons">
          <button type="button" class="secondary" onclick={cancelProvider}>Cancel</button>
          <button type="button" class="submit-btn btn btn-primary" onclick={submitProviderName} disabled={!providerName.trim()}>Go on</button>
        </div>
      {:else if p.kind === "provider-choice"}
        {#if p.knownAs}
          <p class="hint">
            <strong>This device knows you here as {p.knownAs}, not as {p.name}.</strong> If you meant that account, cancel:
            this server may be offering you another one.
          </p>
        {/if}
        {#if p.claim}
          <h2>{fromServer(p.server)}Open {p.name}</h2>
          <p class="hint">
            This server says nobody has opened this account yet. Your provider says who you are, but your messages
            and keys are encrypted with a key only your devices hold, so this device makes that key now.
          </p>
          {#if claimAsked}
            <p class="hint">
              <strong>Have you used this account before?</strong> Then do not go on: a server can hide an account's
              data to get a device to start over. Cancel, and talk to whoever runs this server.
            </p>
          {/if}
          <div class="buttons">
            <button type="button" class="secondary" onclick={cancelProvider}>Cancel</button>
            {#if claimAsked}
              <button type="button" class="submit-btn btn btn-primary" onclick={() => chooseProvider({ kind: "claim" })}>It is my first time, go on</button>
            {:else}
              <button type="button" class="submit-btn btn btn-primary" onclick={() => (claimAsked = true)}>First time here</button>
            {/if}
          </div>
        {:else}
          <h2>{fromServer(p.server)}Unlock {p.name}</h2>
          {#if rememberedHere}
            <p class="hint">This device remembers {p.name} here: it signs in with its own key, and needs nothing else.</p>
            <div class="buttons">
              <!-- Ends the provider's sign-in as "Use my password" does; the connect form then
                   signs in with this device's key (ConnectDialog) -->
              <button type="button" class="submit-btn btn btn-primary provider-device" onclick={() => chooseProvider({ kind: "password" })}>Sign in with this device</button>
            </div>
          {/if}
          <p class="hint">
            Your provider says who you are. Your messages and keys are encrypted with a key only your devices hold,
            so {$refusedKeys.has(accountAt(p.server, p.name)) ? "this device, which the server does not remember any more," : "a new device"} needs one of these.
          </p>
          <!-- W3-16: nothing said what is left to someone with none of them. A reset
               (`admin reclaim`) refuses an account with a password -->
          {#if !p.hasPassword}
            <p class="hint">
              None of them? Then nobody can open what this account kept, the server included. Whoever runs this
              server can reset the account, so that it starts again empty: ask them.
            </p>
          {/if}
          {#if p.problem}<div class="error" role="alert">{p.problem}</div>{/if}
          <div class="field">
            <label for="acct-provider-recovery">Recovery key</label>
            <!-- svelte-ignore a11y_autofocus -->
            <input
              id="acct-provider-recovery"
              type="text"
              placeholder="ABCD-EFGH-…"
              autocomplete="off"
              spellcheck="false"
              autofocus
              bind:value={recoveryText}
              onkeydown={(e) => e.key === "Enter" && recoveryText.trim() && chooseProvider({ kind: "recovery", key: recoveryText.trim() })}
            />
          </div>
          <div class="buttons">
            <button type="button" class="secondary" onclick={cancelProvider}>Cancel</button>
            <button type="button" class="secondary" onclick={() => chooseProvider({ kind: "pair" })}>Ask my other device</button>
            {#if p.hasPassword}
              <button type="button" class="secondary" onclick={() => chooseProvider({ kind: "password" })}>Use my password</button>
            {/if}
            <button type="button" class="submit-btn btn btn-primary" onclick={() => chooseProvider({ kind: "recovery", key: recoveryText.trim() })} disabled={!recoveryText.trim()}>Unlock</button>
          </div>
        {/if}
      {:else if p.kind === "provider-key"}
        <h2>{fromServer(p.server)}Your recovery key</h2>
        <p class="hint">
          Write it down. It is what opens this account on a new device, and nothing replaces it. The account opens when you
          go on. If an earlier try showed you another key, the key from the device where the account opened counts.
        </p>
        <code class="secret">{p.key}</code>
        <button type="button" class="secondary" onclick={() => copy(p.key)}>{copied ? "Copied" : "Copy"}</button>
        <div class="buttons">
          <button type="button" class="secondary" onclick={cancelProvider}>Cancel</button>
          <button type="button" class="submit-btn btn btn-primary" onclick={keySaved} disabled={!armed}>I have written it down</button>
        </div>
      {:else if p.kind === "pair-wait"}
        <h2>{fromServer(p.server)}Check your other device</h2>
        {#if p.code}
          <p class="hint">Type this code on your other device.</p>
          <code class="secret">{p.code}</code>
          <p class="hint">Once it says the code was right, this device takes over and the other one signs out here.</p>
        {:else}
          <p class="hint">It asks whether this is you. Say yes there, and a code to type shows here.</p>
        {/if}
        <div class="buttons">
          <button type="button" class="secondary" onclick={cancelProvider}>Cancel</button>
        </div>
      {:else if p.kind === "pair-same"}
        <h2>{fromServer(p.server)}Did you type this code?</h2>
        {#if p.knownAs}
          <p class="hint"><strong>This device knows you here as {p.knownAs}.</strong> If you meant that account, say no.</p>
        {/if}
        <p class="hint">Your other device answered. Did you type this code on it, and did it say the code was right?</p>
        <code class="secret">{p.code}</code>
        <p class="hint">If you typed nothing there, or it did not say that, say no: this server may be offering a vault of its own.</p>
        <div class="buttons">
          <button type="button" class="secondary" onclick={() => answerSame(false)}>No</button>
          <button type="button" class="submit-btn btn btn-primary" onclick={() => answerSame(true)} disabled={!armed}>Yes, I typed it</button>
        </div>
      {:else if p.kind === "pair-look"}
        <h2>{fromServer(p.server)}A new device asks for your key</h2>
        <p class="hint">
          Someone signed in as you through your provider and asks this device for the key to your messages. Is that you?
        </p>
        <p class="hint">If it is not you, say no and change your provider account's password.</p>
        <div class="buttons">
          <button type="button" class="secondary" onclick={declinePair}>No</button>
          <button type="button" class="submit-btn btn btn-primary" onclick={answerLook} disabled={!armed}>It is me</button>
        </div>
      {:else if p.kind === "pair-ask"}
        <h2>{fromServer(p.server)}Approve a new device?</h2>
        <p class="hint">
          Type the code the new device shows. This device does not show it: it works the code out itself and compares. If the
          new device shows no code, or it is not you, say no. Approving signs this device out here.
        </p>
        <p class="hint">
          <strong>The code stands alone in the new device's window "Check your other device".</strong> A code in an error, a
          message, a notice or another dialog is not it, whoever seems to send it: say no.
        </p>
        <div class="field">
          <label for="acct-pair-code">Code on the new device</label>
          <!-- svelte-ignore a11y_autofocus -->
          <input
            id="acct-pair-code"
            type="text"
            inputmode="numeric"
            autocomplete="off"
            autofocus
            bind:value={code}
            placeholder="123456"
            onkeydown={(e) => e.key === "Enter" && answerPair()}
          />
        </div>
        {#if p.retry}
          <div class="error" role="alert">
            That is not the code. {p.left === 1 ? "One try left" : `${p.left} tries left`}, then this device says no.
          </div>
        {/if}
        <div class="buttons">
          <button type="button" class="secondary" onclick={declinePair}>No</button>
          <button type="button" class="submit-btn btn btn-primary" onclick={answerPair} disabled={!/^\d{6}$/.test(code.trim())}>It is me, hand over the key</button>
        </div>
      {:else if p.kind === "provider-page"}
        <h2>Your code: {p.code}</h2>
        <p class="hint">Open the provider's page. When it comes back, type this code there.</p>
        <div class="buttons">
          <button type="button" class="secondary" onclick={closeProviderPage}>Cancel</button>
          <button
            type="button"
            class="submit-btn btn btn-primary"
            onclick={() => invoke("account_open_page", { url: p.url }).catch((e) => addNotification(String(e), "warning"))}
          >Open the page</button>
        </div>
      {:else if p.kind === "provider-confirm"}
        {@const codes = $account?.info.totp_enabled ?? false}
        <h2>{p.action === "link" ? `Link ${p.provider}` : `Unlink ${p.provider}`}</h2>
        <p class="hint">
          {#if p.action === "link"}You can then sign in here through {p.provider}. A new device still needs your password,
            recovery key or another device to unlock your messages.
          {:else}You will no longer sign in here through {p.provider}.{/if}
        </p>
        {#if providers?.hasPassword}
          <div class="field">
            <label for="acct-provider-password">Password</label>
            <!-- svelte-ignore a11y_autofocus -->
            <input id="acct-provider-password" type="password" autocomplete="current-password" autofocus bind:value={oldPassword} disabled={busy} />
          </div>
        {/if}
        {#if codes}
          <div class="field">
            <label for="acct-provider-code">{useRecovery ? "Recovery code" : "Code from your authenticator app"}</label>
            <input id="acct-provider-code" type="text" autocomplete="one-time-code" bind:value={code} disabled={busy} />
          </div>
          <button type="button" class="link" onclick={() => (useRecovery = !useRecovery)}>
            {useRecovery ? "Use a code from the app" : "Lost your phone? Use a recovery code"}
          </button>
        {/if}
        {#if error}<div class="error" role="alert">{error}</div>{/if}
        <div class="buttons">
          <button type="button" class="secondary" onclick={() => closePrompt()} disabled={busy}>Cancel</button>
          <button type="button" class="submit-btn btn btn-primary" onclick={() => runProvider(p.server, p.provider, p.action)} disabled={busy}>Go on</button>
        </div>
      {:else if p.kind === "recovery"}
        <h2>{fromServer(p.server)}Your {p.renewed ? "new " : ""}recovery key</h2>
        <p class="hint">
          {#if p.renewed}Your old recovery key no longer works. {/if}Write it down and keep it somewhere safe: it
          opens your account's encrypted vault on a new device, and sets a new password if you forget yours ("Forgot
          your password?" when you sign in). VoIPC shows it only now, and the server cannot recover it for you.
        </p>
        <code class="secret">{p.key}</code>
        <button type="button" class="secondary" onclick={() => copy(p.key)}>{copied ? "Copied" : "Copy"}</button>
        <button type="button" class="submit-btn btn btn-primary" onclick={closeRecovery}>I have written it down</button>
      {:else if p.kind === "totp-setup"}
        <h2>{fromServer(p.server)}Set up two-factor codes</h2>
        <p class="hint">
          {#if p.why === "required"}Your role on this server needs a second factor before its rights apply.{/if}
          Scan this with an authenticator app (Aegis, 2FAS, Google Authenticator…), then type the code it shows.
        </p>
        {#if qr}
          <div class="qr">{@html qr}</div>
        {/if}
        <details>
          <summary>Can't scan? Type the key in</summary>
          <code class="secret">{p.secret}</code>
        </details>
        {#if setupPassword}
          <div class="field">
            <label for="acct-setup-password">Password</label>
            <input id="acct-setup-password" type="password" autocomplete="current-password" bind:value={oldPassword} disabled={busy} />
          </div>
        {/if}
        <div class="field">
          <label for="acct-setup-code">Code</label>
          <input
            id="acct-setup-code"
            type="text"
            inputmode="numeric"
            autocomplete="one-time-code"
            bind:value={code}
            placeholder="123456"
            disabled={busy}
            onkeydown={(e) => e.key === "Enter" && submitSetup()}
          />
        </div>
        {#if error}<div class="error" role="alert">{error}</div>{/if}
        {#each provable as provider (provider)}
          <button type="button" class="secondary setup-prove" onclick={() => proveForSetup(p, provider)} disabled={busy}>Confirm it's you with {provider}</button>
        {/each}
        <div class="buttons">
          <button type="button" class="secondary" onclick={() => closePrompt()} disabled={busy}>Later</button>
          <button type="button" class="submit-btn btn btn-primary" onclick={submitSetup} disabled={busy}>Turn on</button>
        </div>
      {:else if p.kind === "cut"}
        {#if p.step === "recovery-key"}
          <h2>{fromServer(p.server)}Keep both recovery keys</h2>
          <p class="hint">
            The connection ended before the server answered. One of them works now: your old recovery key, or this new
            one. Write it down too. To be sure, make another new one once you are connected again.
          </p>
          <code class="secret">{p.key}</code>
          <button type="button" class="secondary" onclick={() => copy(p.key ?? "")}>{copied ? "Copied" : "Copy"}</button>
        {:else if p.step === "codes"}
          <h2>{fromServer(p.server)}Two-factor codes may be on</h2>
          <p class="hint">
            The connection ended before the server answered. Keep the entry in your authenticator app. Once you are
            connected again, open your account here: if it offers to set up two-factor codes, they are off, so set them
            up again. If it does not, they are on, but you have no recovery codes: ask an admin to reset your codes,
            then set them up again.
          </p>
        {:else if p.step === "password"}
          <h2>{fromServer(p.server)}Your password may have changed</h2>
          <p class="hint">
            The connection ended before the server answered. Sign in with your new password. If the server refuses it,
            your old one still works.
          </p>
        {:else}
          <h2>{fromServer(p.server)}Your account may be deleted</h2>
          <p class="hint">
            The connection ended before the server answered. Connect again: if you can still sign in, the account is
            still there, and you can delete it again.
          </p>
        {/if}
        <button type="button" class="submit-btn btn btn-primary" onclick={closeCut}>{p.step === "recovery-key" ? "I have written it down" : "Done"}</button>
      {:else if p.kind === "safety"}
        <h2>{fromServer(p.server)}Verify {p.name}</h2>
        <p class="hint">
          Compare this number with {p.name} in person or on a call. If it matches theirs, nobody — not even this
          server — stands between your encrypted messages. It changes when either of you gets a new identity.
        </p>
        <code class="secret codes safety">{p.number}</code>
        <button type="button" class="submit-btn btn btn-primary" onclick={() => closePrompt()}>Done</button>
      {:else if p.kind === "cloud"}
        <h2>Keep your messages here too?</h2>
        <p class="hint">
          With a copy on {fromServer(p.server).replace(/: $/, "") || "this server"}, what you write reaches your
          other devices, and the people it is for read it when they come back. What others keep here reaches you
          either way. {isWeb
            ? "A browser keeps no chat of its own: a reload brings back what has a copy here, and whoever writes a message decides whether it gets one."
            : "This device keeps them only in its own chat history, if that is on."}
        </p>
        <p class="hint small">
          The copy is end-to-end encrypted: the server cannot read it. It does learn who wrote in which channel or
          conversation, when, how long each message is and when its copy may be deleted, and which channels you keep.
          Kept messages are signed by you, so the people they are for can prove you wrote them, and whoever gets into
          your account later can read them.
        </p>
        {#if $shareRights.get(p.server)}
          <label class="check">
            <input type="checkbox" bind:checked={shareChoice} disabled={busy} />
            <span>Share with people who join a channel later</span>
          </label>
          <p class="hint small">
            They can read what you keep there from before they joined, and ask your app for recent chat, which they see as your word. Off, they read from when they joined. One switch for all your servers, also in Settings → Privacy & data.
          </p>
        {/if}
        {#if error}<div class="error" role="alert">{error}</div>{/if}
        <div class="buttons">
          <button type="button" class="secondary" onclick={() => submitCloud(p.server, false)} disabled={busy}>
            {isWeb ? "No copies" : "Only on this device"}
          </button>
          <button type="button" class="submit-btn btn btn-primary" onclick={() => submitCloud(p.server, true)} disabled={busy}>
            Keep a copy here
          </button>
        </div>
      {:else if p.kind === "account" && $account}
        <!-- `p` follows the store: a handler reads p.server before closePrompt(). -->
        <h2>{$account.name}</h2>
        <p class="hint">
          {$account.info.scopes.includes("*") ? "Admin" : $account.info.scopes.length ? privilegeNames($account.info.scopes) : "Member"}
          · two-factor codes {$account.info.totp_enabled ? "on" : "off"}
        </p>
        <div class="rows">
          {#if community(get(olderRelay.peek(p.server))?.protocol ?? null)}
            <form class="row" onsubmit={(e) => { e.preventDefault(); saveDisplayName(p.server); }}>
              <input
                aria-label="Display name"
                placeholder="Display name (beside @{shortName($account.name)})"
                maxlength="32"
                bind:value={displayName}
              />
              <button type="submit" class="secondary">Save</button>
            </form>
            <div class="row">
              <span>Profile picture{#if profilePicture}: <strong>set</strong>{/if}. Anyone on this server can see it, and the server knows who fetched it.</span>
              <label class="secondary file-pick" use:filePick>
                Choose…
                <input type="file" accept="image/*" hidden onchange={(e) => pickPicture(p.server, e.currentTarget)} />
              </label>
              {#if profilePicture}
                <button type="button" class="secondary" onclick={() => setProfilePicture(p.server, null).catch((e) => addNotification(String(e), "warning"))}>Remove</button>
              {/if}
            </div>
          {/if}
          <div class="row">
            <span>Messages kept on this server: <strong>{$account.cloud ? "yes" : "no"}</strong></span>
            <button type="button" class="secondary" onclick={() => { const server = p.server; closePrompt(); askCloud(server); }}>Change</button>
          </div>
          {#if providers?.hasPassword !== false}
            <div class="row">
              <span>Password</span>
              <button type="button" class="secondary" onclick={() => { const server = p.server; closePrompt(); reset(); showPrompt({ kind: "password", server }); }}>Change</button>
            </div>
          {/if}
          {#each providers?.offered ?? [] as provider (provider)}
            {@const linked = providers?.linked.find((l) => l.kind === provider)}
            <div class="row">
              <span>{provider}{#if linked}: linked as <strong>{linked.name}</strong>{/if}</span>
              {#if linked}
                {#if !providers?.hasPassword && !$account.info.totp_enabled}
                  <button type="button" class="secondary" onclick={() => runProvider(p.server, provider, "prove")}>Confirm it's you</button>
                {/if}
                <button type="button" class="secondary" onclick={() => { const server = p.server; closePrompt(); reset(); showPrompt({ kind: "provider-confirm", server, provider, action: "unlink" }); }}>Unlink</button>
              {:else}
                <button type="button" class="secondary" onclick={() => { const server = p.server; closePrompt(); reset(); showPrompt({ kind: "provider-confirm", server, provider, action: "link" }); }}>Link</button>
              {/if}
            </div>
          {/each}
          {#if newRecoveryKey(get(olderRelay.peek(p.server))?.protocol ?? null)}
            <div class="row">
              <span>Recovery key</span>
              <button type="button" class="secondary" onclick={() => { const server = p.server; closePrompt(); reset(); showPrompt({ kind: "recovery-new", server }); }}>New</button>
            </div>
          {/if}
          {#if !$account.info.totp_enabled}
            <div class="row">
              <span>Two-factor codes protect the account on new devices.</span>
              <button type="button" class="secondary" onclick={() => { const server = p.server; closePrompt(); askTotpSetup(server); }}>Set up</button>
            </div>
          {/if}
          {#if $account.cloud}
            <div class="row">
              <span>Messages you kept here</span>
              <button type="button" class="secondary" onclick={() => { const server = p.server; closePrompt(); reset(); showPrompt({ kind: "delete", server, what: "kept" }); }}>Delete</button>
            </div>
          {/if}
          <div class="row">
            <span>If this device is remembered, it signs in {providers?.hasPassword === false ? "by itself" : "without the password"}.</span>
            <button
              type="button"
              class="secondary"
              onclick={() => forgetDevice(p.server)}
            >Forget</button>
          </div>
        </div>
        <div class="buttons">
          <button type="button" class="secondary danger" onclick={() => { const server = p.server; closePrompt(); reset(); showPrompt({ kind: "delete", server, what: "account" }); }}>Delete account…</button>
          <button type="button" class="submit-btn btn btn-primary" onclick={() => closePrompt()}>Done</button>
        </div>
      {:else if p.kind === "delete" && p.what === "kept"}
        <h2>{fromServer(p.server)}Delete your kept messages?</h2>
        <p class="hint">
          Every message you kept on this server goes from it, in every channel and conversation. Copies people's
          devices already fetched may stay there. New messages are still kept while copies are on.
        </p>
        <div class="buttons">
          <button type="button" class="secondary" onclick={() => closePrompt()}>Cancel</button>
          <button type="button" class="submit-btn btn btn-danger" onclick={submitDelete}>Delete them</button>
        </div>
      {:else if p.kind === "delete"}
        {@const codes = $account?.info.totp_enabled ?? false}
        <h2>{fromServer(p.server)}Delete your account?</h2>
        <p class="hint">
          This deletes {$account?.name ?? "the account"} on this server for good: its vault (your identity and the
          people you verified), the messages it kept, its remembered devices and its sessions. The name is free for
          someone else afterwards. What other people wrote to you, and copies of your messages their devices already
          have, stay theirs.
          {#if moves(get(olderRelay.peek(p.server))?.protocol ?? null)}Your posts imported from Discord go too.{/if}
        </p>
        <div class="field">
          <label for="acct-delete-name">Type the account's name</label>
          <!-- svelte-ignore a11y_autofocus -->
          <input id="acct-delete-name" type="text" autocomplete="off" autofocus bind:value={confirmName} disabled={busy} />
        </div>
        {#if providers?.hasPassword !== false}
          <div class="field">
            <label for="acct-delete-password">Password</label>
            <input id="acct-delete-password" type="password" autocomplete="current-password" bind:value={oldPassword} disabled={busy} />
          </div>
        {:else if !codes}
          <p class="hint">Confirm it's you first, from the account panel, if this says so.</p>
        {/if}
        {#if codes}
          <div class="field">
            <label for="acct-delete-code">{useRecovery ? "Recovery code" : "Code from your authenticator app"}</label>
            <input id="acct-delete-code" type="text" autocomplete="one-time-code" bind:value={code} disabled={busy} />
          </div>
          <button type="button" class="link" onclick={() => (useRecovery = !useRecovery)}>
            {useRecovery ? "Use a code from the app" : "Lost your phone? Use a recovery code"}
          </button>
        {/if}
        {#if error}<div class="error" role="alert">{error}</div>{/if}
        <div class="buttons">
          <button type="button" class="secondary" onclick={() => closePrompt()} disabled={busy}>Cancel</button>
          <button type="button" class="submit-btn btn btn-danger" onclick={submitDelete} disabled={busy}>Delete account</button>
        </div>
      {:else if p.kind === "password"}
        {@const codes = $account?.info.totp_enabled ?? false}
        <h2>{fromServer(p.server)}Change your password</h2>
        <p class="hint">
          Your other devices are signed out and need the new password. Your recovery key stays the same.
        </p>
        <div class="field">
          <label for="acct-old-password">Current password</label>
          <!-- svelte-ignore a11y_autofocus -->
          <input id="acct-old-password" type="password" autocomplete="current-password" autofocus bind:value={oldPassword} disabled={busy} />
        </div>
        <div class="field">
          <label for="acct-new-password">New password</label>
          <input id="acct-new-password" type="password" autocomplete="new-password" bind:value={newPassword} disabled={busy} />
        </div>
        <div class="field">
          <label for="acct-new-password2">New password again</label>
          <input
            id="acct-new-password2"
            type="password"
            autocomplete="new-password"
            bind:value={newPassword2}
            disabled={busy}
            onkeydown={(e) => e.key === "Enter" && !codes && submitPassword()}
          />
        </div>
        {#if codes}
          <div class="field">
            <label for="acct-password-code">{useRecovery ? "Recovery code" : "Code from your authenticator app"}</label>
            <input
              id="acct-password-code"
              type="text"
              inputmode={useRecovery ? "text" : "numeric"}
              autocomplete="one-time-code"
              bind:value={code}
              placeholder={useRecovery ? "abcd-efgh-jkmn" : "123456"}
              disabled={busy}
              onkeydown={(e) => e.key === "Enter" && submitPassword()}
            />
          </div>
          <button type="button" class="link" onclick={() => (useRecovery = !useRecovery)}>
            {useRecovery ? "Use a code from the app" : "Lost your phone? Use a recovery code"}
          </button>
        {/if}
        {#if error}<div class="error" role="alert">{error}</div>{/if}
        <div class="buttons">
          <button type="button" class="secondary" onclick={() => closePrompt()} disabled={busy}>Cancel</button>
          <button type="button" class="submit-btn btn btn-primary" onclick={submitPassword} disabled={busy}>Change password</button>
        </div>
      {:else if p.kind === "recovery-new"}
        {@const codes = $account?.info.totp_enabled ?? false}
        <h2>{fromServer(p.server)}New recovery key</h2>
        <p class="hint">
          The recovery key you have now stops working, and only the new one resets your password. An account made
          before VoIPC 1.3 gets its reset key this way: until then, a device that remembers it could reset it too.
        </p>
        {#if providers?.hasPassword !== false}
          <div class="field">
            <label for="acct-recovery-password">Password</label>
            <!-- svelte-ignore a11y_autofocus -->
            <input
              id="acct-recovery-password"
              type="password"
              autocomplete="current-password"
              autofocus
              bind:value={oldPassword}
              disabled={busy}
              onkeydown={(e) => e.key === "Enter" && !codes && submitRecoveryNew()}
            />
          </div>
        {:else if !codes}
          <p class="hint">Confirm it's you first, from the account panel, if this says so.</p>
        {/if}
        {#if codes}
          <div class="field">
            <label for="acct-recovery-code">{useRecovery ? "Recovery code" : "Code from your authenticator app"}</label>
            <input
              id="acct-recovery-code"
              type="text"
              inputmode={useRecovery ? "text" : "numeric"}
              autocomplete="one-time-code"
              bind:value={code}
              placeholder={useRecovery ? "abcd-efgh-jkmn" : "123456"}
              disabled={busy}
              onkeydown={(e) => e.key === "Enter" && submitRecoveryNew()}
            />
          </div>
          <button type="button" class="link" onclick={() => (useRecovery = !useRecovery)}>
            {useRecovery ? "Use a code from the app" : "Lost your phone? Use a recovery code"}
          </button>
        {/if}
        {#if error}<div class="error" role="alert">{error}</div>{/if}
        <div class="buttons">
          <button type="button" class="secondary" onclick={() => closePrompt()} disabled={busy}>Cancel</button>
          <button type="button" class="submit-btn btn btn-primary" onclick={submitRecoveryNew} disabled={busy}>
            {busy ? "Making it…" : "Make a new key"}
          </button>
        </div>
      {:else if p.kind === "recovery-codes"}
        <h2>{fromServer(p.server)}Recovery codes</h2>
        <p class="hint">
          Each one signs you in once without your phone. Keep them with your recovery key; they are shown only now.
        </p>
        <code class="secret codes">{p.codes.join("\n")}</code>
        <button type="button" class="secondary" onclick={() => copy(p.codes.join("\n"))}>{copied ? "Copied" : "Copy"}</button>
        <button type="button" class="submit-btn btn btn-primary" onclick={() => closePrompt()}>Done</button>
      {/if}
    </div>
  </div>
{/if}

<style>
  .overlay {
    position: fixed;
    inset: 0;
    background: var(--scrim);
    display: flex;
    align-items: center;
    justify-content: center;
    /* Above the connect dialog (100) and the setup pop-ups (200/210): a
       sign-in waiting for a code must not sit behind them. */
    z-index: var(--z-account);
  }

  .dialog {
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 28px;
    width: 380px;
    max-width: calc(100% - 32px);
    display: flex;
    flex-direction: column;
    gap: 14px;
    /* The window can be 640×480: the dialog scrolls, its buttons stay reachable */
    max-height: calc(100% - 32px);
    overflow-y: auto;
  }

  h2 {
    text-align: center;
    font-size: var(--fs-2xl);
    color: var(--text-primary);
  }

  .hint {
    text-align: center;
    font-size: var(--fs-body);
    color: var(--text-secondary);
  }

  .field {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  label {
    font-size: var(--fs-sm);
    color: var(--text-secondary);
    text-transform: uppercase;
    letter-spacing: 0.5px;
  }

  .secret {
    display: block;
    padding: 10px;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: 6px;
    font-family: monospace;
    font-size: var(--fs-md);
    word-break: break-all;
    text-align: center;
    user-select: all;
  }

  .codes {
    white-space: pre;
  }

  .small {
    font-size: var(--fs-sm);
  }

  .check {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    text-transform: none;
    letter-spacing: normal;
    font-size: var(--fs-body);
    color: var(--text-primary);
  }

  .rows {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .row {
    display: flex;
    align-items: center;
    gap: 10px;
    font-size: var(--fs-body);
  }

  .row span {
    flex: 1;
  }

  .safety {
    white-space: normal;
    letter-spacing: 1px;
    line-height: 1.8;
  }

  .qr {
    align-self: center;
    background: white;
    padding: 8px;
    border-radius: 6px;
    line-height: 0;
  }

  .link {
    background: none;
    border: none;
    color: var(--text-primary);
    text-decoration: underline;
    font-size: var(--fs-sm);
    cursor: pointer;
    align-self: center;
  }

  .error {
    color: var(--danger);
    font-size: var(--fs-body);
    text-align: center;
  }

  .buttons {
    display: flex;
    gap: 8px;
  }

  .buttons > * {
    flex: 1;
  }

  .submit-btn {
    padding: 10px;
    font-size: var(--fs-md);
  }

  .secondary:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  /* The other way out of a step (Cancel, Later, Copy). It set no colours of
     its own and so wore the browser's grey button on every dark palette. */
  .secondary {
    padding: 10px;
    font-size: var(--fs-md);
    background: var(--bg-tertiary);
    color: var(--text-primary);
    border: 1px solid var(--border);
  }

  .secondary:hover:not(:disabled) {
    background: var(--bg-hover);
  }

  .danger {
    color: var(--danger);
  }
</style>
