//! The accounts database: `Relay` over l4f-accounts (its store, vault and slots), opening and
//! migrating it, the privileges it keeps, and the tables of the areas that are nothing but
//! tables. What the relay does with them (sign-in, requests, the admin's) sits beside it in
//! `accounts`; the areas with both halves keep theirs there until their tables move here.

pub mod at_connect;
pub mod bans;
pub(super) mod bootstrap;
pub(crate) mod config;
pub mod gates;
pub mod layout;
pub mod links;
pub mod log;
pub mod modlog;
pub mod placeholder;
pub mod profile;
pub(super) mod relay;
pub mod restrict;
pub mod scopes;

use voipc_protocol::messages::AccountReply;

use relay::Relay;

/// A request refused, in the words the client shows.
pub(crate) fn refused(request: &str, reason: &str) -> AccountReply {
    AccountReply::Error {
        request: request.into(),
        reason: reason.into(),
    }
}
pub mod archive;
pub mod import;
pub mod provider;
