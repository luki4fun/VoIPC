// Keying for one connection: pairwise Signal sessions, sender keys, the media key, and the
// messages that wait for a session. network.rs's e2e half does the same on the desktop.

import type { MessageRefs, PreKeyBundleData } from "./wasm";
import type { Session } from "./session";

/** Queued chat messages older than this are dropped instead of sent. */
const PENDING_MESSAGE_TTL_MS = 60_000;

export type PendingTarget =
  | { kind: "channel"; channelId: number }
  | { kind: "direct"; targetUserId: number }
  // On the live path nothing opens a session with someone before there is something to say
  | { kind: "poke"; targetUserId: number };

/** A message waiting for encryption to become available (app_state.rs PendingMessage). */
export interface PendingMessage {
  target: PendingTarget;
  /** The id this message was shown under; the copy that goes out keeps it. */
  id: string;
  content: string;
  /**
   * The destruction timer this message was written under, in seconds.
   *
   * Kept with the message rather than read again when the queue drains: the
   * timer belongs to what the user wrote, and a channel whose policy changed
   * while their message sat here must not silently rewrite it.
   */
  ttlSecs?: number;
  /** What it answers and the thread it belongs to; kept for the same reason. */
  refs?: MessageRefs;
  queuedAt: number;
}

/** Fields of a decoded ServerMessage variant. */
type Body = Record<string, any>;

export class E2e {
  readonly s: Session;

  constructor(s: Session) {
    this.s = s;
  }

  // Pairwise session tracking (app_state.rs SignalState). Keys are user ids.
  private readonly establishedSessions = new Set<number>();
  private readonly pendingSessions = new Set<number>();
  private pendingMessages: PendingMessage[] = [];

  /** Whether a pairwise session with `userId` is up. */
  hasSession(userId: number): boolean {
    return this.establishedSessions.has(userId);
  }

  /** The live path dropped the session with `userId`. */
  sessionGone(userId: number): void {
    this.establishedSessions.delete(userId);
  }

  /** A message that waits for a session (`drainPending`, `drainPendingDms`). */
  queuePending(message: PendingMessage): void {
    this.pendingMessages.push(message);
  }

  /** The safety number with `userId` (account_session.rs safety_number). Nobody has met
   *  anyone until they write, and Verify is to work with anyone online: a person's own
   *  click, so their bundle is asked for, and comes through the pin check. */
  safetyNumber(userId: number): string {
    if (!this.s.account) throw new Error("Sign in to an account to verify people");
    const live = this.s.signal.identityOf(userId);
    try {
      const number = this.s.account.safetyNumber(userId, this.s.signal.bundle().identity_key, live);
      this.s.account.verified(this.s, userId);
      return number;
    } catch (e) {
      if (live !== undefined || !this.s.account.isAccount(userId)) throw e;
      if (!this.pendingSessions.has(userId)) {
        this.pendingSessions.add(userId);
        this.s.sendControl({ RequestPreKeyBundle: { target_user_id: userId } });
      }
      throw new Error("Asked for their key. Try again in a moment.");
    }
  }

  /** The identities the Signal stores took in for the last message, against
   *  the pins as a fetched bundle is (account.rs check_seen). Taken on every
   *  connection, so a guest's list does not grow. */
  checkSeen(): void {
    const seen = this.s.signal.takeSeen();
    for (const { user_id, key } of seen) {
      // A session kept from before that disagrees with the pin is no use to anyone
      if (this.s.account?.checkIdentity(this.s, user_id, key)) this.s.signal.liveDropKeptSession(user_id);
    }
  }

  /** A pairwise decrypt, with the identity it took in (a session the peer
   *  opened, which no bundle check sees) checked against the pins before
   *  anything it decrypted is shown: a changed key is warned of no later
   *  than its first message (S-012; network.rs `check_seen_now`). */
  decrypt(fromUserId: number, ciphertext: Uint8Array, messageType: number): Uint8Array {
    try {
      return this.s.signal.decrypt(fromUserId, ciphertext, messageType);
    } finally {
      this.checkSeen();
    }
  }

  requestPrekeyBundlesForUsers(users: { user_id: number }[]): void {
    for (const user of users) {
      const uid = user.user_id;
      // 0 is nobody: a join or leave in a channel that hides who is in it
      // reaches outsiders as a count, without a person attached.
      if (uid === 0 || uid === this.s.userId) continue;
      if (this.establishedSessions.has(uid) || this.pendingSessions.has(uid)) continue;
      this.pendingSessions.add(uid);
      this.s.sendControl({ RequestPreKeyBundle: { target_user_id: uid } });
    }
  }

  /** Establish the pairwise session, then hand over our sender key (and media key) for the room we stand in. */
  onPrekeyBundle(remoteUserId: number, bundle: PreKeyBundleData): void {
    const queued = this.pendingMessages.some(
      (m) =>
        (m.target.kind === "direct" || m.target.kind === "poke") &&
        m.target.targetUserId === remoteUserId &&
        Date.now() - m.queuedAt < PENDING_MESSAGE_TTL_MS,
    );
    if (!queued && !this.s.signal.liveBundleWanted(remoteUserId, this.s.channelId)) {
      // Verify's, or what it was for has run out: its identity is what counted, and went past
      // the pins. Nothing to send means no session (`live_bundle_wanted`).
      this.pendingSessions.delete(remoteUserId);
      this.s.messaging.drainPendingDms(remoteUserId);
      return;
    }
    try {
      this.s.signal.establishSession(remoteUserId, bundle);
    } catch (e) {
      console.warn(`failed to establish E2E session with ${remoteUserId}:`, e);
      this.pendingSessions.delete(remoteUserId);
      return;
    }
    this.markEstablished(remoteUserId);

    // A text channel's key goes to who a check named, and a session opening names nobody
    if (this.s.channelId !== 0) this.distributeSenderKeyToUser(this.s.channelId, remoteUserId);
  }

  distributeSenderKeyToUser(channelId: number, targetUserId: number): void {
    if (this.s.gk.room(channelId)) return;
    // The server relays a distribution only between two members of the channel
    // it names and drops the rest; recording one of those as distributed makes
    // reciprocation skip a member who never received anything.
    if (!this.s.signal.isMember(channelId, targetUserId)) return;
    let encrypted: { ciphertext: Uint8Array; message_type: number };
    try {
      const distribution = this.s.signal.createSenderKeyDistribution(this.s.userId, channelId);
      encrypted = this.s.signal.encrypt(targetUserId, distribution);
    } catch (e) {
      console.warn(`failed to distribute sender key to ${targetUserId}:`, e);
      return;
    }
    this.s.sendControl({
      DistributeSenderKey: {
        channel_id: channelId,
        target_user_id: targetUserId,
        distribution_message: encrypted.ciphertext,
        message_type: encrypted.message_type,
      },
    });
    this.distributeMediaKeyToUser(channelId, targetUserId);
    this.s.signal.recordDistributed(channelId, targetUserId);
  }

  /** Send our media key for `channelId` over the pairwise session, if we hold one. */
  private distributeMediaKeyToUser(channelId: number, targetUserId: number): void {
    // Under the group key the ring's key is our own, from the room's epoch key: never handed over
    if (this.s.gk.room(channelId) || !this.s.mediaKeys.hasChannel(channelId)) return;
    const bytes = this.s.mediaKeys.toBytes();
    if (!bytes) return;
    try {
      const { ciphertext, message_type } = this.s.signal.encrypt(targetUserId, bytes);
      this.s.sendControl({
        DistributeMediaKey: {
          channel_id: channelId,
          target_user_id: targetUserId,
          encrypted_media_key: ciphertext,
          message_type,
        },
      });
    } catch (e) {
      console.warn(`failed to distribute media key to ${targetUserId}:`, e);
    }
  }

  /** Mint a generation of our own and tell the UI, if it superseded. */
  mintMediaKey(channelId: number, keyId: number): boolean {
    if (this.s.gk.room(channelId)) return false;
    try {
      if (!this.s.mediaKeys.generate(channelId, keyId, this.s.userId)) return false;
    } catch (e) {
      console.error("media key generation failed:", e);
      return false;
    }
    this.s.emit("media-key-installed", { channel_id: channelId, key_id: keyId });
    return true;
  }

  /**
   * Mint the channel's next media key and hand it to whoever is left, if we
   * are the one elected to (network.rs rotate_media_key_if_minter).
   *
   * A member who walks out keeps the key of the room they were in, so the key
   * does not outlive the membership it was given for. Nobody is asked who does
   * it: every member elects the lowest remaining user id from the roster they
   * hold, and `MediaKeys.install` settles a tie the same way everywhere.
   */
  rotateMediaKeyIfMinter(channelId: number): void {
    // Channel 0 carries no media, so it never gets a key to rotate
    if (channelId === 0 || this.s.signal.mediaKeyMinter(channelId) !== this.s.userId) return;
    // The one after ours, or the channel's first where we hold none — the
    // member who held it has left and nobody else is going to send one. Same
    // answer as the desktop client, from the same Rust (media_keys.rs
    // next_generation), because this is the rule the two used to disagree on.
    const nextId = this.s.mediaKeys.nextGeneration(channelId);
    if (!this.mintMediaKey(channelId, nextId)) return;
    for (const uid of this.s.signal.othersIn(channelId, this.s.userId)) {
      this.distributeMediaKeyToUser(channelId, uid);
    }
  }

  /** Install a member's media key if it supersedes what we hold for the channel we are in. */
  onMediaKeyReceived(channelId: number, fromUserId: number, ciphertext: Uint8Array, messageType: number): void {
    if (this.s.gk.room(channelId)) return;
    // The same check the sender key makes, and for a bigger prize: this is the
    // key our microphone encrypts under. The server relays a media key only
    // between two members of the channel it names — but the server is the
    // adversary here, so without this anybody who can open a pairwise session
    // with us hands us the key we then speak under.
    if (!this.s.signal.sharesChannelWith(this.s.channelId, channelId, fromUserId)) {
      console.warn(`media key from ${fromUserId} for channel ${channelId}: not a member, dropped`);
      return;
    }
    let plaintext: Uint8Array;
    try {
      plaintext = this.decrypt(fromUserId, ciphertext, messageType);
    } catch (e) {
      console.warn(`media key from ${fromUserId} rejected:`, e);
      return;
    }
    // A PreKeySignalMessage establishes the session on our side as well
    if (messageType === 1) this.markEstablished(fromUserId);
    if (channelId !== this.s.channelId) return;
    try {
      // `install` decides: a key for another channel is refused outright, a
      // later generation wins, and within one generation the lower minter
      // does — so two members who disagreed about the roster for a moment
      // converge instead of going deaf to each other.
      if (this.s.mediaKeys.install(plaintext, this.s.channelId)) {
        this.s.emit("media-key-installed", { channel_id: channelId, key_id: this.s.mediaKeys.keyId ?? 0 });
      }
    } catch (e) {
      console.warn(`media key from ${fromUserId} rejected:`, e);
    }
  }

  /** Decrypt pairwise, process the distribution, reciprocate, drain queued channel messages. */
  onSenderKeyReceived(channelId: number, fromUserId: number, ciphertext: Uint8Array, messageType: number): void {
    if (this.s.gk.room(channelId)) return;
    // The mirror of the check distributeSenderKeyToUser makes outbound. The
    // server relays a distribution only between two members — but the server
    // is the adversary here, and without this a stranger with a colluding
    // relay installs a key for a channel they were never in and writes to it.
    if (!this.s.signal.sharesChannelWith(this.s.channelId, channelId, fromUserId)) {
      console.warn(`sender key from ${fromUserId} for channel ${channelId}: not a member, dropped`);
      return;
    }
    try {
      const plaintext = this.decrypt(fromUserId, ciphertext, messageType);
      this.s.signal.processSenderKeyDistribution(fromUserId, channelId, plaintext);
    } catch (e) {
      console.warn(`failed to process sender key from ${fromUserId}:`, e);
      return;
    }
    if (messageType === 1) this.markEstablished(fromUserId);
    this.s.signal.recordReceived(channelId, fromUserId);

    if (!this.s.signal.hasDistributed(channelId, fromUserId)) {
      this.distributeSenderKeyToUser(channelId, fromUserId);
    }
    this.s.messaging.drainPendingChannelMessages(channelId);

    // A member whose sender key arrives holds a pairwise session with us (they
    // just used it), so this is the moment to ask them for recent chat — once
    // each, for as many sharers as we lined up.
    if (channelId !== 0 && this.s.signal.takeHistoryWanted(channelId, fromUserId)) {
      this.s.sendControl({ RequestChannelHistory: { channel_id: channelId, target_user_id: fromUserId } });
    }
  }

  markEstablished(userId: number): void {
    this.establishedSessions.add(userId);
    this.pendingSessions.delete(userId);
    this.s.signal.liveSessionUp(userId);
    // The session they opened is the one what we queued for them waited for
    this.s.messaging.drainPendingDms(userId);
  }

  /**
   * Take the queued messages for `matches`, dropping those older than the TTL.
   * `undelivered` is the event that says so: they were shown as sent (H4-10).
   */
  takePending(
    matches: (t: PendingTarget) => boolean,
    undelivered: [string, Record<string, number>],
  ): { target: PendingTarget; id: string; content: string; ttlSecs?: number; refs?: MessageRefs }[] {
    const now = Date.now();
    const send: { target: PendingTarget; id: string; content: string; ttlSecs?: number; refs?: MessageRefs }[] = [];
    const remaining: PendingMessage[] = [];
    let expired = 0;
    for (const m of this.pendingMessages) {
      if (!matches(m.target)) remaining.push(m);
      else if (now - m.queuedAt < PENDING_MESSAGE_TTL_MS) send.push({ target: m.target, id: m.id, content: m.content, ttlSecs: m.ttlSecs, refs: m.refs });
      else expired++;
    }
    if (expired > 0) {
      console.warn(`dropped ${expired} expired pending messages`);
      this.s.emit(undelivered[0], { ...undelivered[1], expired });
    }
    this.pendingMessages = remaining;
    return send;
  }

  /**
   * Rotate our own sender key for a channel somebody has left, and hand the
   * new one to the members still there (network.rs rotate_sender_key_if_stale).
   *
   * Before sending rather than on the leave itself, so an idle member never
   * pays for it: only whoever writes next does.
   */
  rotateSenderKeyIfStale(channelId: number): void {
    // The chain is forgotten before the target list is read, not after: in a
    // two-person channel the one member who held our key is also the one who
    // left, and returning early on that empty list without forgetting is how
    // the next person to join was handed the chain the leaver still had.
    for (const targetUserId of this.s.signal.takeRotationTargets(this.s.userId, channelId)) {
      this.distributeSenderKeyToUser(channelId, targetUserId);
    }
  }

  handlePreKeyBundle(b: Body): void {
    // Their identity against the one first seen for their account.
    this.s.account?.checkIdentity(this.s, b.user_id, b.bundle.identity_key);
    this.onPrekeyBundle(b.user_id, b.bundle);
  }

  handlePreKeyBundleUnavailable(b: Body): void {
    // Remove from pending so we don't loop
    this.pendingSessions.delete(b.user_id);
    this.s.signal.liveNoBundle(b.user_id);
    // What waited for that session is going nowhere, and looks sent. It
    // need not mean they left: the request may be what was refused.
    const before = this.pendingMessages.length;
    this.pendingMessages = this.pendingMessages.filter(
      (m) => !((m.target.kind === "direct" || m.target.kind === "poke") && m.target.targetUserId === b.user_id),
    );
    const expired = before - this.pendingMessages.length;
    if (expired > 0) this.s.emit("dm-undelivered", { user_id: b.user_id, expired, kept: this.s.account?.keptFor(b.user_id) ?? false });
  }
}
