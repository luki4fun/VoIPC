//! The relay's accounts database: `Relay` over l4f-accounts (its store, vault and slots), opening and
//! migrating it, the privileges it keeps, and the tables of the areas that are nothing but
//! tables. What the relay does with them (sign-in, requests, the admin's) sits beside it in
//! `accounts`; the areas with both halves keep theirs there until their tables move here.

/// Dispatch over the two backends the relay is built with: the statement text is the same
/// (`$N` binds by number on both), the pool types are not. The relay's `accounts.rs` has the same
/// for its own statements.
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

pub mod at_connect;
pub mod audit;
pub mod bans;
pub mod bootstrap;
pub mod config;
pub mod gates;
pub mod layout;
pub mod links;
pub mod log;
pub mod modlog;
pub mod placeholder;
pub mod profile;
pub mod relay;
pub mod restrict;
pub mod scopes;

use voipc_protocol::messages::AccountReply;

pub use relay::Relay;

/// A request refused, in the words the client shows.
pub fn refused(request: &str, reason: &str) -> AccountReply {
    AccountReply::Error {
        request: request.into(),
        reason: reason.into(),
    }
}
pub mod archive;
pub mod import;
pub mod provider;
