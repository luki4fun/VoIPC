//! The accounts database: `Relay` over l4f-accounts (its store, vault and slots), opening and
//! migrating it, the privileges it keeps, and the tables of the areas that are nothing but
//! tables. What the relay does with them (sign-in, requests, the admin's) sits beside it in
//! `accounts`; the areas with both halves keep theirs there until their tables move here.

pub mod bans;
pub(super) mod bootstrap;
pub mod gates;
pub mod links;
pub(super) mod relay;
pub mod restrict;
pub mod scopes;
