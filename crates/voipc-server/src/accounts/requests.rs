//! Answering a signed-in account's requests: the budget every request spends first,
//! then the handler that owns it.

use super::*;

mod credentials;
mod devices;
mod gk_seats;
mod kept_log;
mod provider_links;

/// What a handler of an account request works with, once `handle_request` found a
/// signed-in account within its budget.
#[derive(Clone, Copy)]
pub(super) struct AccountCx<'a> {
    pub(super) state: &'a Arc<ServerState>,
    pub(super) session_id: u32,
    pub(super) tx: &'a ControlTx,
    pub(super) ask: Option<u32>,
    pub(super) relay: &'a Arc<Relay>,
    pub(super) user: &'a User,
    pub(super) info: &'a SessionInfo,
    pub(super) peer_ip: IpAddr,
    pub(super) vault_proven: bool,
    pub(super) binding: Option<[u8; voipc_crypto::bind::BIND_LEN]>,
    pub(super) ctx: &'a Ctx,
    pub(super) now: i64,
}

impl AccountCx<'_> {
    /// An answer to this request, carrying the client's ask number back.
    pub(super) fn reply(&self, r: AccountReply) -> ServerMessage {
        ServerMessage::Account(asked(self.ask, r))
    }

    /// Why this connection may not write what outlives it: its sign-in was ended in the
    /// database, by the server's shell, and `revalidate` has yet to find it here. A device
    /// key or codes added in those minutes would let whoever was put out back in, or keep
    /// the owner out.
    pub(super) async fn signed_out(&self) -> Result<Option<&'static str>> {
        let token = self
            .state
            .sessions
            .get(&self.session_id)
            .and_then(|s| s.account.as_ref().map(|a| a.token.clone()));
        let lives = match token {
            Some(token) => self
                .relay
                .accounts
                .session_from_token(&token, self.now)
                .await?
                .is_some(),
            None => false,
        };
        Ok((!lives).then_some("You were signed out of this server. Sign in again."))
    }
}

/// How long opening the vault counts as a recent password (`AccountSession::vault_proven`):
/// what a password sign-in has.
pub(super) const VAULT_PROVEN: Duration = Duration::from_secs(15 * 60);

/// One `AccountRequest` from a signed-in connection.
pub async fn handle_request(
    state: &Arc<ServerState>,
    session_id: u32,
    req: AccountRequest,
    tx: &ControlTx,
) -> Result<()> {
    // `AdminAsk` is `Admin` with a number of the client's that every answer carries back,
    // a refusal too (protocol v22, W2-31)
    let (req, ask) = match req {
        AccountRequest::AdminAsk { ask, op, code } => {
            (AccountRequest::Admin { op, code }, Some(ask))
        }
        req => (req, None),
    };
    let reply = |r: AccountReply| ServerMessage::Account(asked(ask, r));
    let Some(relay) = state.accounts.clone() else {
        return voipc_relay_control::send_msg(
            tx,
            &reply(refused("Account", "This relay has no accounts.")),
        );
    };
    relay.bind_gk(&state.gk);
    let Some((user, info, peer_ip, vault_proven, binding)) =
        state.sessions.get(&session_id).and_then(|s| {
            s.account.as_ref().map(|a| {
                (
                    a.user.clone(),
                    a.info.clone(),
                    s.peer_ip,
                    a.vault_proven.is_some_and(|at| at.elapsed() < VAULT_PROVEN),
                    a.binding,
                )
            })
        })
    else {
        return voipc_relay_control::send_msg(
            tx,
            &reply(refused("Account", "Sign in with an account first.")),
        );
    };
    // Database work, so budgeted on its own beside the 50 messages a second
    // every message shares (1.0 audit H1-03). The variant's name is what a
    // client's error handling goes by.
    let reads_log = matches!(
        req,
        AccountRequest::WrapsFetch { .. }
            | AccountRequest::LogFetch { .. }
            | AccountRequest::LogKeys { .. }
            | AccountRequest::LogIndex
            | AccountRequest::ArchiveFetch { .. }
            | AccountRequest::ArchiveChannels
            | AccountRequest::LogMemberIds { .. }
            | AccountRequest::ChainFetch { .. }
            | AccountRequest::WrapsPage { .. }
            | AccountRequest::OwnChains { .. }
            | AccountRequest::OwnBuckets { .. }
            | AccountRequest::BucketLists { .. }
            | AccountRequest::OwnChainRows { .. }
            | AccountRequest::VaultPage { .. }
            | AccountRequest::EpochChainKeys { .. }
            | AccountRequest::SelfRowsList { .. }
            | AccountRequest::RowMakers { .. }
    );
    let searches = matches!(req, AccountRequest::ArchiveSearch { .. });
    let allowed = state.sessions.get_mut(&session_id).is_some_and(|mut s| {
        if searches {
            s.archive_search_rate.try_consume()
        } else if reads_log {
            s.log_read_rate.try_consume()
        } else {
            s.account_rate.try_consume()
        }
    });
    if !allowed {
        let name = format!("{req:?}");
        let name = name.split([' ', '{', '(']).next().unwrap_or("Account");
        return voipc_relay_control::send_msg(
            tx,
            &reply(refused(name, "Too many requests at once; slow down.")),
        );
    }
    let ctx = relay.ctx(peer_ip, voipc_protocol::codec::APP_VERSION);
    let now = util::now();
    let cx = AccountCx {
        state,
        session_id,
        tx,
        ask,
        relay: &relay,
        user: &user,
        info: &info,
        peer_ip,
        vault_proven,
        binding,
        ctx: &ctx,
        now,
    };
    let out = match req {
        AccountRequest::DeviceChallenge => devices::on_device_challenge(&cx).await?,
        AccountRequest::DeviceAdd {
            device_id,
            public_key,
            signature,
        } => devices::on_device_add(&cx, device_id, public_key, signature).await?,
        // Only a key of this account goes (l4f looks it up by the user), from any session of
        // theirs and without a recent sign-in: dropping your own key gives nothing
        AccountRequest::DeviceForget { device_id } => {
            devices::on_device_forget(&cx, device_id).await?
        }
        AccountRequest::TotpSetup => credentials::on_totp_setup(&cx)?,
        AccountRequest::TotpEnable { sealed, code } => {
            match credentials::on_totp_enable(&cx, sealed, code).await? {
                Some(out) => out,
                None => return Ok(()),
            }
        }
        AccountRequest::VaultPut { k, v, expect } => {
            relay.vault_put(user.id, &k, &v, expect).await?
        }
        AccountRequest::VaultPage { k } => relay.vault_page(user.id, &k).await?,
        AccountRequest::ProviderList => provider::linked::list(&relay, &user).await?,
        AccountRequest::ProviderStart {
            kind,
            link,
            secret,
            totp,
            recovery_code,
        } => {
            provider_links::on_provider_start(&cx, kind, link, secret, totp, recovery_code).await?
        }
        AccountRequest::ProviderUnlink {
            kind,
            secret,
            totp,
            recovery_code,
        } => provider_links::on_provider_unlink(&cx, kind, secret, totp, recovery_code).await?,
        AccountRequest::PairNonce { pair, nonce } => {
            devices::on_pair_nonce(&cx, pair, nonce).await?;
            return Ok(());
        }
        AccountRequest::PairApprove { pair, wrapped } => {
            devices::on_pair_approve(&cx, pair, wrapped).await?;
            return Ok(());
        }
        AccountRequest::PairDecline { pair } => {
            devices::on_pair_decline(&cx, pair).await?;
            return Ok(());
        }
        AccountRequest::LogPurge { conv } => log::purge(&relay, user.id, conv.as_deref()).await?,
        AccountRequest::DeleteAccount {
            secret,
            totp,
            recovery_code,
        } => match credentials::on_delete_account(&cx, secret, totp, recovery_code).await? {
            Some(out) => out,
            None => return Ok(()),
        },
        AccountRequest::RecoveryKeyNew {
            secret,
            recovery_slot,
            reset_key,
            totp,
            recovery_code,
        } => {
            credentials::on_recovery_key_new(
                &cx,
                secret,
                recovery_slot,
                reset_key,
                totp,
                recovery_code,
            )
            .await?
        }
        AccountRequest::PasswordChange {
            old_secret,
            new_secret,
            pass_slot,
            totp,
            recovery_code,
        } => {
            credentials::on_password_change(
                &cx,
                old_secret,
                new_secret,
                pass_slot,
                totp,
                recovery_code,
            )
            .await?
        }
        AccountRequest::LogKeyPublish { logkey, sig } => {
            log::publish(&relay, user.id, &logkey, &sig).await?
        }
        AccountRequest::LogKeys { accounts } => kept_log::on_log_keys(&cx, accounts).await?,
        AccountRequest::KeptKemPublish { kem, sig } => {
            log::publish_kem(&relay, user.id, &kem, &sig).await?
        }
        AccountRequest::EpochPut { conv, epoch, wraps } => {
            kept_log::on_epoch_put(&cx, conv, epoch, wraps).await?
        }
        AccountRequest::WrapsFetch { conv } => log::wraps(&relay, user.id, &conv)
            .await
            .unwrap_or_else(|e| read_failed("WrapsFetch", e)),
        AccountRequest::LogAppend {
            conv,
            epoch,
            ct,
            ttl_secs,
        } => kept_log::on_log_append(&cx, conv, epoch, ct, ttl_secs).await?,
        AccountRequest::LogFetch { conv, after } => log::fetch(&relay, user.id, &conv, after)
            .await
            .unwrap_or_else(|e| read_failed("LogFetch", e)),
        AccountRequest::LogIndex => kept_log::on_log_index(&cx).await?,
        AccountRequest::LogJoin { conv } => kept_log::on_log_join(&cx, conv).await?,
        AccountRequest::LogJoinMany { convs } => kept_log::on_log_join_many(&cx, convs).await?,
        AccountRequest::ChainPut {
            conv,
            epoch,
            self_wrap,
            step,
            link,
            wraps,
            buckets,
            seals,
            last,
        } => {
            kept_log::on_chain_put(
                &cx, conv, epoch, self_wrap, step, link, wraps, buckets, seals, last,
            )
            .await?
        }
        AccountRequest::LogMemberIds { conv, after } => {
            log::chains::member_ids(&relay, user.id, &conv, after)
                .await
                .unwrap_or_else(|e| read_failed("LogMemberIds", e))
        }
        AccountRequest::ChainFetch { conv, after } => {
            log::chains::chain_fetch(&relay, user.id, &conv, after)
                .await
                .unwrap_or_else(|e| read_failed("ChainFetch", e))
        }
        AccountRequest::WrapsPage { conv, asks } => {
            log::chains::wraps_page(&relay, user.id, &conv, &asks)
                .await
                .unwrap_or_else(|e| read_failed("WrapsPage", e))
        }
        AccountRequest::OwnChains { conv, before } => {
            log::chains::own_chains(&relay, user.id, &conv, before)
                .await
                .unwrap_or_else(|e| read_failed("OwnChains", e))
        }
        AccountRequest::OwnBuckets { conv, after } => {
            log::chains::own_buckets(&relay, user.id, &conv, after)
                .await
                .unwrap_or_else(|e| read_failed("OwnBuckets", e))
        }
        AccountRequest::BucketLists { conv, wanted } => {
            log::chains::bucket_lists(&relay, user.id, &conv, &wanted)
                .await
                .unwrap_or_else(|e| read_failed("BucketLists", e))
        }
        AccountRequest::OwnChainRows { conv, chain, after } => {
            log::chains::own_chain_rows(&relay, user.id, &conv, chain, after)
                .await
                .unwrap_or_else(|e| read_failed("OwnChainRows", e))
        }
        AccountRequest::LogLeave { conv } => log::leave(&relay, user.id, &conv).await?,
        AccountRequest::LogMembers { conv } => log::members_of(&relay, user.id, &conv)
            .await
            .unwrap_or_else(|e| read_failed("LogMembers", e)),
        AccountRequest::Admin { op, code } => admin::answered(admin::handle(&cx, op, code).await),
        // Made `Admin` above
        AccountRequest::AdminAsk { .. } => refused("Admin", "Something went wrong."),
        AccountRequest::KeyChallenge if relay.accounts.hostkey(user.id).await?.is_none() => {
            refused("KeyChallenge", voipc_protocol::messages::NOT_KEYED)
        }
        AccountRequest::KeyChallenge => devices::on_key_challenge(&cx)?,
        AccountRequest::KeyStepUp {
            challenge,
            signature,
            totp,
            recovery_code,
            web,
        } => devices::on_key_step_up(&cx, challenge, signature, totp, recovery_code, web).await?,
        AccountRequest::LoginKeySet {
            login_key,
            identity_sig,
            pass_slot,
            web,
        } => devices::on_login_key_set(&cx, login_key, identity_sig, pass_slot, web).await?,
        AccountRequest::ProfileSet { name } => {
            profile::set_name(state, &relay, session_id, &user, name).await?
        }
        AccountRequest::ProfilePictureSet { image } => {
            profile::set_picture(state, &relay, session_id, &user, image).await?
        }
        // Who reads what here, and what they look for, goes in no log and no counter
        AccountRequest::ArchiveFetch {
            channel_id,
            thread,
            before,
            pinned,
        } => archive::reading::fetch(
            state, &relay, session_id, user.id, channel_id, thread, before, pinned,
        )
        .await
        .unwrap_or_else(|e| read_failed("ArchiveFetch", e)),
        AccountRequest::ArchiveSearch {
            channel_id,
            query,
            from,
        } => archive::search::search(state, &relay, session_id, user.id, channel_id, query, from)
            .await
            .unwrap_or_else(|e| read_failed("ArchiveSearch", e)),
        AccountRequest::ArchiveMine { action, scope } => {
            archive::wishes::mine(state, &relay, session_id, user.id, action, scope)
                .await
                .unwrap_or_else(|e| read_failed("ArchiveMine", e))
        }
        AccountRequest::ArchiveChannels => archive::reading::channels(state, &relay, session_id)
            .await
            .unwrap_or_else(|e| read_failed("ArchiveChannels", e)),
        // The group key's (C4). With the switch off only the kept reads are served (1h).
        AccountRequest::SeatKeysPublish { .. } if !state.gk.on => {
            refused("SeatKeysPublish", GROUP_KEY_OFF)
        }
        AccountRequest::SelfRowPut { .. } if !state.gk.on => refused("SelfRowPut", GROUP_KEY_OFF),
        AccountRequest::EpochChainStart { .. } if !state.gk.on => {
            refused("EpochChainStart", GROUP_KEY_OFF)
        }
        AccountRequest::SeatKeysPublish {
            kem,
            dh,
            n,
            made,
            sig,
        } => gk_seats::on_seat_keys_publish(&cx, kem, dh, n, made, sig).await?,
        AccountRequest::SelfRowPut { rows } => gk_seats::on_self_row_put(&cx, rows).await?,
        AccountRequest::EpochChainStart {
            conv,
            epoch,
            self_wrap,
            link,
            group,
            gen,
            gk_epoch,
            sealed,
            last,
        } => {
            gk_seats::on_epoch_chain_start(
                &cx, conv, epoch, self_wrap, link, group, gen, gk_epoch, sealed, last,
            )
            .await?
        }
        AccountRequest::EpochChainKeys { conv, chains } => {
            log::chains::gk_chain_keys(&relay, user.id, &conv, &chains)
                .await
                .unwrap_or_else(|e| read_failed("EpochChainKeys", e))
        }
        AccountRequest::SelfRowsList { after, limit } => {
            gk_seats::on_self_rows_list(&cx, after, limit).await?
        }
        AccountRequest::RowMakers {
            group,
            gen,
            sk,
            sx,
            after,
        } => row_makers(state, user.id.0, &group, &gen, (sk, sx), after.as_deref()).await,
    };
    voipc_relay_control::send_msg(tx, &reply(out))
}
