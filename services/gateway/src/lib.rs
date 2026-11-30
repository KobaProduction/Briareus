//! Briareus Gateway: domain values, application use cases, infrastructure and presentation.
mod application;
mod bootstrap;
mod config;
mod domain;
mod infrastructure;
mod presentation;

pub use bootstrap::run;
pub use infrastructure::oidc_client;
