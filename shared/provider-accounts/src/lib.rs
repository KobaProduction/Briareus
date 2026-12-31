//! Independently owned encrypted account persistence for each V1 provider Hand.
//!
//! The Panel is only an authenticated administrative client. Its schema, key,
//! availability, and runtime URL are not inputs to this crate. Each Hand uses a
//! fixed schema and the existing shared Briareus encryption key. Explicit staged transfer is sealed
//! before operations; an empty or partial store never becomes live by accident.
#![forbid(unsafe_code)]

mod adapter;
pub use adapter::{AccountAdapter, AccountProbe, ProbeAuth, Registration};
mod client;
mod http;
mod http_body;
mod model;
mod store;
mod verify;
pub use client::ProviderAccountAdminClient;
pub use http::{
    Manifest, PROVIDER_ACCOUNT_ADMIN_PATH, ProviderAccountActivationStatus, Revoke,
    provider_accounts_router, provider_accounts_router_with_routes,
};
pub use model::{
    AccountMutation, AccountPublic, CommitIdentity, GitRuntimePolicy, ImportAccount,
    ProviderAccountError, ProviderHand, RevisionedAccount, SignozGrant, SignozRuntimePolicy,
};
pub use store::ProviderAccountStore;
