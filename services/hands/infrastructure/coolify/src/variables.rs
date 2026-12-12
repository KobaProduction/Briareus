//! Scope and lifetime rules for variable metadata and one-use confirmations.
use briareus_hand_core::{HandError, ResolvedAccount};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;

static SHARED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\{\{\s*(?:team|project|environment|server)\.[^{}]+\}\}").unwrap()
});
static REDACTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[*•●]{6,}$").unwrap());
const METADATA: &str = "uuid key is_preview is_runtime is_buildtime is_shared is_shown_once is_locked is_literal is_multiline version created_at updated_at";

fn locked(row: &Value) -> bool {
    row["is_shown_once"] == true || row["is_locked"] == true
}

fn shared(row: &Value) -> bool {
    row["is_shared"] == true
        || ["value", "real_value"]
            .iter()
            .any(|key| row[key].as_str().is_some_and(|s| SHARED.is_match(s)))
}

fn available(row: &Value) -> Option<&str> {
    if locked(row) {
        return None;
    }
    ["real_value", "value"]
        .iter()
        .filter_map(|k| row[k].as_str())
        .find(|s| !REDACTED.is_match(s))
}

fn mask(s: &str) -> String {
    let count = s.chars().count();
    if count < 8 {
        return "*".repeat(count);
    }
    let first: String = s.chars().take(2).collect();
    let last: String = s.chars().skip(count - 2).collect();
    format!("{first}{}{last}", "*".repeat((count - 4).min(32)))
}

#[derive(Clone, Copy)]
pub enum SummaryView {
    Application,
    SharedStatus,
    SharedMasked,
}

fn value_status(row: &Value, value: Option<&str>) -> &'static str {
    if locked(row) {
        "locked"
    } else {
        match value {
            None => "unavailable",
            Some("") => "empty",
            Some(_) => "configured",
        }
    }
}

pub fn summary(row: &Value, view: SummaryView) -> Value {
    let mut result = crate::api::project(row, METADATA);
    let value = available(row);
    result["configured"] = json!(value.map(|value| !value.is_empty()));
    result["value_length"] = json!(value.map(|value| value.chars().count()));
    result["value_status"] = json!(value_status(row, value));
    if matches!(view, SummaryView::SharedMasked) {
        result["masked_value"] = json!(value.map(mask));
    }
    if !matches!(view, SummaryView::Application) {
        result["is_shared"] = json!(true);
    }
    result
}

pub fn local_value(row: &Value) -> Result<&str, HandError> {
    if locked(row) {
        return Err(invalid("Locked application variables cannot be read"));
    }
    if shared(row) {
        return Err(invalid(
            "Shared or shared-referencing application variables cannot be read",
        ));
    }
    let value = available(row).ok_or_else(|| invalid("Coolify did not disclose this application value. A full read requires API permission 'read:sensitive', the token owner's Admin/Owner role and access to this application. Locked or redacted values remain unavailable; do not enable root to work around this restriction."))?;
    if value.chars().count() > 65_536 {
        return Err(invalid(
            "Application variable exceeds the maximum permitted read size",
        ));
    }
    Ok(value)
}

fn invalid(message: &str) -> HandError {
    HandError::Invalid(message.to_owned())
}

#[derive(Clone, PartialEq, Eq)]
struct Scope {
    account: String,
    revision: String,
    application: String,
    key: String,
}
impl Scope {
    fn new(a: &ResolvedAccount, application: &str, key: &str) -> Self {
        Self {
            account: a.id.clone(),
            revision: a.updated_at.clone(),
            application: application.into(),
            key: key.into(),
        }
    }
}

struct Pending {
    scope: Scope,
    expires: Instant,
}
pub struct Confirmations {
    pending: Mutex<HashMap<String, Pending>>,
    pub ttl: u64,
    capacity: usize,
}

pub struct ReadConfirmation<'a> {
    pub account: &'a ResolvedAccount,
    pub application: &'a str,
    pub key: &'a str,
    pub token: &'a str,
    pub confirmed: bool,
    pub purpose: &'a str,
}

fn validate_read_confirmation(request: &ReadConfirmation<'_>) -> Result<(), HandError> {
    if !request.confirmed {
        return Err(invalid("Explicit permission confirmation is required"));
    }
    if !(12..=500).contains(&request.purpose.trim().chars().count()) {
        return Err(invalid(
            "Provide a specific 12-500 character purpose before reading",
        ));
    }
    Ok(())
}

impl Confirmations {
    pub fn new(ttl: u64, capacity: usize) -> anyhow::Result<Self> {
        anyhow::ensure!(
            (30..=600).contains(&ttl),
            "COOLIFY_READ_CONFIRM_TTL_SECONDS must be between 30 and 600"
        );
        anyhow::ensure!(
            (1..=1024).contains(&capacity),
            "COOLIFY_READ_CONFIRM_MAX_PENDING must be between 1 and 1024"
        );
        Ok(Self {
            pending: Mutex::new(HashMap::new()),
            ttl,
            capacity,
        })
    }
    pub fn issue(&self, a: &ResolvedAccount, app: &str, key: &str) -> Result<String, HandError> {
        let now = Instant::now();
        let mut pending = self.pending.lock().map_err(|_| HandError::Configuration)?;
        pending.retain(|_, p| p.expires > now);
        if pending.len() >= self.capacity {
            return Err(invalid("Too many pending variable read confirmations"));
        }
        let challenge = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        pending.insert(
            challenge.clone(),
            Pending {
                scope: Scope::new(a, app, key),
                expires: now + Duration::from_secs(self.ttl),
            },
        );
        Ok(challenge)
    }
    pub fn consume(&self, request: &ReadConfirmation<'_>) -> Result<(), HandError> {
        validate_read_confirmation(request)?;
        let grant = self
            .pending
            .lock()
            .map_err(|_| HandError::Configuration)?
            .remove(request.token)
            .filter(|pending| pending.expires > Instant::now())
            .ok_or_else(|| invalid("Read confirmation is invalid, expired or already used"))?;
        if grant.scope != Scope::new(request.account, request.application, request.key) {
            return Err(invalid(
                "Read confirmation is not valid for this account, application and key",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protected_variables_are_never_returned() {
        for row in [
            json!({"value":"fixture", "is_locked":true}),
            json!({"value":"fixture", "is_shown_once":true}),
            json!({"value":"fixture", "is_shared":true}),
            json!({"value":"{{project.KEY}}", "real_value":"fixture"}),
            json!({"value":"******"}),
        ] {
            assert!(local_value(&row).is_err());
            assert!(
                summary(&row, SummaryView::Application)
                    .get("value")
                    .is_none()
            );
        }
        assert_eq!(mask("short"), "*****");
        assert_eq!(mask("ab1234cd"), "ab****cd");
    }
}
