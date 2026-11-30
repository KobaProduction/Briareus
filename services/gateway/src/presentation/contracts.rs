//! Gateway-owned wire contracts. Vendor JSON and Hand payloads remain flexible.
use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct HealthReply {
    pub status: &'static str,
    pub node: String,
    pub commit: String,
}

#[derive(Serialize)]
pub(crate) struct ServiceUnavailable {
    pub code: &'static str,
    pub service: String,
}

#[derive(Clone, Serialize)]
pub(crate) struct IdentityMetadata {
    pub version: u8,
    pub node_id: String,
    pub public_origin: String,
}

#[derive(Serialize)]
pub(crate) struct IdentityProof<'a> {
    pub version: u8,
    pub node_id: &'a str,
    pub subject: String,
    pub username: String,
    pub display_name: String,
    pub roles: Vec<String>,
    pub expires_at: u64,
    pub client_id: String,
    pub scopes: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct SessionView {
    pub authenticated: bool,
    pub subject: String,
    pub display_name: String,
    pub locale: Option<String>,
    pub expires_at: u64,
    pub csrf_token: String,
}

#[derive(Serialize)]
struct ErrorCode {
    code: &'static str,
}

#[derive(Serialize)]
pub(crate) struct ErrorReply {
    error: ErrorCode,
}
impl ErrorReply {
    pub(crate) fn new(code: &'static str) -> Self {
        Self {
            error: ErrorCode { code },
        }
    }
}
