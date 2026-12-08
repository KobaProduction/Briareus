//! Independently owned encrypted account persistence for each V1 provider Hand.
//!
//! The Panel is only an authenticated administrative client. Its schema, key,
//! availability, and runtime URL are not inputs to this crate. Each Hand uses a
//! fixed schema and the existing shared Briareus encryption key. Explicit staged transfer is sealed
//! before operations; an empty or partial store never becomes live by accident.
#![forbid(unsafe_code)]

mod client;
mod http;
mod model;
mod store;
mod verify;

pub use client::OwnerAdminClient;
pub use http::{Manifest, OWNER_ACCOUNTS_PATH, OwnershipStatus, Revoke, owner_accounts_router};
pub use model::{
    AccountMutation, AccountPublic, CommitIdentity, GitRuntimePolicy, ImportAccount, Owner,
    OwnerError, RevisionedAccount, SignozGrant, SignozRuntimePolicy,
};
pub use store::OwnerStore;
