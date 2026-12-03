//! Opt-in relay accounts (`[accounts]` in the config), on l4f-accounts.
//!
//! What the relay keeps for an account, and nothing more:
//! - its name and an Argon2id hash of a secret the client derives from the
//!   password (`AuthContinue::Secret`), never the password itself;
//! - the second-factor secret, sealed under the key file, which lives outside
//!   the database;
//! - device public keys, roles, an audit log with hashed addresses;
//! - the account's vault: items the client encrypted under a key derived
//!   from the password, which the relay never sees;
//! - the public half of the account's identity key.
//!
//! Guests are untouched. With `mode = "off"` (the default) none of this exists.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use bytes::BytesMut;
use dashmap::DashMap;
use l4f_accounts::keys::Keys;
use l4f_accounts::model::{AccountId, SessionInfo, User};
use l4f_accounts::service::{
    Accounts, Config, Ctx, Host, InviteForm, LoginStep, NewSession, RegisterForm,
};
use l4f_accounts::store::{PutBlob, PutLimited, Store, StoreConn};
use l4f_accounts::{pow, scope, util, IpMode};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Semaphore;
use tracing::{info, warn};
use voipc_crypto::bind::Binding;
use voipc_protocol::codec::{decode_client_msg, encode_server_msg};
use voipc_protocol::conv::dm_parties;
use voipc_protocol::messages::{
    AccountReply, AccountRequest, AuthContinue, AuthStep, ClientMessage, ServerMessage,
};
use voipc_protocol::types::{
    AccountInfo, AccountStart, ChatMod, PowChallenge, PreKeyBundleData, Registration,
    RelayAccounts, ReportTaker, VaultBlob, PIN_PAGES,
};

use crate::config::{AccountsConfig, AccountsMode, RegistrationMode};
use crate::gk::group::cause as gk_cause;
use crate::state::ServerState;
use voipc_relay_control::ControlTx;

/// Dispatch over the two backends the relay is built with: the statement text
/// is the same (`$N` binds by number on both), the pool types are not.
macro_rules! db {
    ($store:expr, $pool:ident => $body:block) => {
        match $store {
            Store::Pg(b) => {
                let $pool = &b.0;
                $body
            }
            Store::Lite(b) => {
                let $pool = &b.0;
                $body
            }
        }
    };
}

mod admin;
pub mod archive;
pub mod at_connect;
pub mod bans;
pub mod gates;
pub mod gk;
pub mod import;
#[cfg(test)]
mod kept_sync_tests;
pub mod layout;
pub mod links;
pub mod log;
pub mod modlog;
pub mod placeholder;
pub mod profile;
pub mod provider;
pub mod restrict;
pub mod scopes;
pub use scopes::*;
mod requests;
pub use self::requests::handle_request;

mod bootstrap;
mod log_membership;
mod moderators;
mod relay;
mod revalidate;
mod seats;
mod secrets;
mod sign_in;
use self::bootstrap::{
    check_key, ensure_moderator, master_key, migrate_relay, owner_only_sqlite, redact, relay_id,
};
pub(crate) use self::bootstrap::{l4f_config, sqlite_backup};
use self::log_membership::kept_post_ok;
pub(crate) use self::log_membership::{
    gated_out_of_log, locked_log, locked_logs_at_boot, out_of_log,
};
#[cfg(test)]
pub(crate) use self::moderators::CHAT_MODS_MAX;
pub(crate) use self::moderators::{
    chat_mods_at_connect, holds_hide, holds_mention_power, holds_share_history,
    mention_power_at_connect, refresh_chat_mods, takers_away,
};
use self::relay::{
    vault_item_ok, NOT_THIS_KEY, RESET_KEY_LEN, SLOT_LEN, SLOT_RESET, VAULT_MAX_ITEMS, VAULT_NS,
    VAULT_TOTAL_BYTES,
};
pub(crate) use self::relay::{Relay, GK_NS, PINS_NS};
use self::revalidate::tell;
#[cfg(test)]
pub(crate) use self::revalidate::{apply_scopes, scope_read};
pub(crate) use self::revalidate::{counted, refresh, revalidate, REVALIDATE_MINUTES};
#[cfg(test)]
use self::seats::{makers_page, ROW_MAKERS_PAGE};
use self::seats::{row_makers, seat_keys_publish};
use self::secrets::{
    confirm_again_key, delete_account, login_key_set, password_change, prove_recent,
    recovery_key_new, sign_out_account, KeyProof,
};
use self::sign_in::{
    gk_device_at_connect, next, second_factor, secret_text, step, unexpected, DEVKEY_KIND,
    STEP_WAIT,
};
pub(crate) use self::sign_in::{replace_pass_slot, sign_in, SignedIn, BUSY, NOT_THIS_CONNECTION};

/// `reply`, with the number it was asked with, if any (`AccountRequest::AdminAsk`).
pub(crate) fn asked(ask: Option<u32>, reply: AccountReply) -> AccountReply {
    match ask {
        Some(ask) => voipc_protocol::codec::encode_asked(ask, &reply).unwrap_or(reply),
        None => reply,
    }
}

const GROUP_KEY_OFF: &str = "This relay does not use the group key.";

fn refused(request: &str, reason: &str) -> AccountReply {
    AccountReply::Error {
        request: request.into(),
        reason: reason.into(),
    }
}

/// A database error reading the log: answered, since the client waits for
/// this reply before it reads its next conversation, and in the words that
/// make it try again (`voipc_crypto::sync`).
fn read_failed(request: &str, e: anyhow::Error) -> AccountReply {
    warn!("{request}: {e:#}");
    refused(
        request,
        "The stored messages could not be read just now; slow down.",
    )
}

/// A statement against the relay's database, for tests that play a relay
/// doing what it should not, or age rows.
#[cfg(test)]
pub(crate) async fn raw(relay: &Relay, sql: &str) -> Result<i64> {
    let n = db!(relay.store(), pool => {
        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql.to_string())).fetch_optional(pool).await?.unwrap_or(0)
    });
    Ok(n)
}

#[cfg(test)]
mod tests;
