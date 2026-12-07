//! Remote-only Appium MCP integration core. The upstream server owns device
//! automation; Briareus owns profile admission, session ownership and routing.
pub mod engine;
pub mod mcp;
pub mod profiles;
pub mod sessions;
pub mod state;

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum Error {
    #[error("Invalid operator Appium profile configuration")]
    Configuration,
    #[error("Unknown approved device profile")]
    UnknownProfile,
    #[error("Invalid or unsupported mobile operation")]
    InvalidOperation,
    #[error("Device profile is already reserved")]
    Busy,
    #[error("No owned mobile session for this connection")]
    NotOwned,
    #[error("Appium session outcome unknown; operator must verify remote cleanup before reuse")]
    Uncertain,
    #[error("Upstream Appium MCP unavailable")]
    Unavailable,
    #[error("Upstream rejected the mobile operation")]
    Rejected,
    #[error("Upstream response exceeds the permitted size")]
    ResponseLimit,
}
