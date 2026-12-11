//! Domain-separated, short-lived context issued only after Gateway OIDC verification.
//! This is an assertion within the existing trusted private service boundary,
//! never a public token or a grant. Grants are owned by Skills Manager.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

pub const SKILLS_IDENTITY_HEADER: &str = "x-briareus-skill-identity";
pub const SKILLS_OPERATOR_HEADER: &str = "x-briareus-skill-operator";
const DOMAIN: &[u8] = b"briareus/v1/skills-manager/identity/v1\0";
const MAX_TTL: u64 = 120;

pub fn unix_now() -> Option<u64> {
    Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs())
}
pub fn principal_key(subject: &str, client_id: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"briareus/v1/skills-manager/principal/v1\0");
    for part in [subject, client_id] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    format!("{:x}", hash.finalize())
}
pub fn valid_principal_key(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn valid_label(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillClient {
    pub id: String,
    pub client_id: String,
    pub display_name: String,
}
impl SkillClient {
    pub fn valid(&self) -> bool {
        valid_principal_key(&self.id)
            && valid_label(&self.client_id)
            && valid_label(&self.display_name)
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Assertion {
    version: u8,
    node: String,
    client: SkillClient,
    issued_at: u64,
    expires_at: u64,
}
/// Only a successfully authenticated assertion can construct this value.
#[derive(Clone)]
pub struct VerifiedSkillClient(Assertion);
impl VerifiedSkillClient {
    pub fn client(&self) -> &SkillClient {
        &self.0.client
    }
    pub fn active(&self) -> bool {
        unix_now().is_some_and(|now| now >= self.0.issued_at && now < self.0.expires_at)
    }
}

#[derive(Clone)]
pub struct SkillsIdentityKey {
    secret: Zeroizing<String>,
    node: String,
}
impl SkillsIdentityKey {
    pub fn new(secret: &str, node: &str) -> Option<Self> {
        if secret.is_empty() || secret != secret.trim() || !valid_label(node) {
            return None;
        }
        Some(Self {
            secret: Zeroizing::new(secret.to_owned()),
            node: node.to_owned(),
        })
    }
    fn mac(&self, encoded: &str) -> Option<Hmac<Sha256>> {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.secret.as_bytes()).ok()?;
        mac.update(DOMAIN);
        mac.update(encoded.as_bytes());
        Some(mac)
    }
    pub fn issue(
        &self,
        subject: &str,
        client_id: &str,
        display_name: &str,
        token_expiry: u64,
    ) -> Option<String> {
        let now = unix_now()?;
        if subject.is_empty() || subject.len() > 4096 || token_expiry <= now {
            return None;
        }
        let client = SkillClient {
            id: principal_key(subject, client_id),
            client_id: client_id.to_owned(),
            display_name: display_name.to_owned(),
        };
        if !client.valid() {
            return None;
        }
        let assertion = Assertion {
            version: 1,
            node: self.node.clone(),
            client,
            issued_at: now,
            expires_at: token_expiry.min(now.checked_add(MAX_TTL)?),
        };
        let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&assertion).ok()?);
        let tag = URL_SAFE_NO_PAD.encode(self.mac(&body)?.finalize().into_bytes());
        Some(format!("{body}.{tag}"))
    }
    pub fn verify(&self, value: &str) -> Option<VerifiedSkillClient> {
        if value.len() > 4096 {
            return None;
        }
        let (body, tag) = value.split_once('.')?;
        let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
        self.mac(body)?.verify_slice(&tag).ok()?;
        let decoded = URL_SAFE_NO_PAD.decode(body).ok()?;
        let assertion: Assertion = serde_json::from_slice(&decoded).ok()?;
        if assertion.version != 1
            || assertion.node != self.node
            || !assertion.client.valid()
            || assertion.expires_at.checked_sub(assertion.issued_at)? > MAX_TTL
        {
            return None;
        }
        let verified = VerifiedSkillClient(assertion);
        verified.active().then_some(verified)
    }
}
#[derive(
    Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SkillPermission {
    /// Existing, approved GitHub source update; not a user-issued grant.
    Update,
    Review,
    Edit,
    Import,
    Activate,
    Configure,
    Policy,
    Delete,
    Export,
}
#[derive(
    Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct GrantScope {
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub package: Option<String>,
    #[serde(default)]
    pub skill: Option<String>,
}
impl GrantScope {
    pub fn source(source: &str) -> Self {
        Self {
            source: Some(source.into()),
            ..Default::default()
        }
    }
    pub fn skill(source: &str, package: &str, name: &str) -> Self {
        Self {
            source: Some(source.into()),
            package: Some(package.into()),
            skill: Some(name.into()),
        }
    }
    pub fn covers(&self, requested: &Self) -> bool {
        fn includes(a: &Option<String>, b: &Option<String>) -> bool {
            a.as_ref().is_none_or(|v| b.as_ref() == Some(v))
        }
        includes(&self.source, &requested.source)
            && includes(&self.package, &requested.package)
            && includes(&self.skill, &requested.skill)
    }
    pub fn valid(&self) -> bool {
        fn slug(s: &str) -> bool {
            !s.is_empty()
                && s.len() <= 64
                && !s.starts_with('-')
                && !s.ends_with('-')
                && !s.contains("--")
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        }
        !(self.package.is_some() && self.source.is_none()
            || self.skill.is_some() && self.package.is_none())
            && [&self.source, &self.package, &self.skill]
                .iter()
                .all(|s| s.as_deref().is_none_or(slug))
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillGrant {
    pub permission: SkillPermission,
    pub scope: GrantScope,
}
impl SkillGrant {
    pub fn valid(&self) -> bool {
        self.scope.valid()
            && (!matches!(
                self.permission,
                SkillPermission::Activate | SkillPermission::Import
            ) || self.scope.package.is_none())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClientAccess {
    pub client: SkillClient,
    pub grants: Vec<SkillGrant>,
    #[serde(default = "updates_enabled_default")]
    pub updates_enabled: bool,
}
fn updates_enabled_default() -> bool { false }
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DelegationEvent {
    pub actor: String,
    pub operation: String,
    pub scope: GrantScope,
    pub at: u64,
    pub target_client: Option<String>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DelegationState {
    pub generation: u64,
    pub clients: Vec<ClientAccess>,
    pub events: Vec<DelegationEvent>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantUpdate {
    pub generation: u64,
    pub grants: Vec<SkillGrant>,
    /// Absence preserves the existing setting for older clients.
    #[serde(default)]
    pub updates_enabled: Option<bool>,
    #[serde(default)]
    pub forget: bool,
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identity_is_bound_to_client_node_and_expiry() {
        let key = SkillsIdentityKey::new("fixture-token", "node").unwrap();
        let now = unix_now().unwrap();
        let signed = key.issue("user", "client", "Example", now + 600).unwrap();
        let verified = key.verify(&signed).unwrap();
        assert_eq!(verified.client().id, principal_key("user", "client"));
        assert_ne!(verified.client().id, principal_key("user", "another"));
        assert!(
            SkillsIdentityKey::new("fixture-token", "other")
                .unwrap()
                .verify(&signed)
                .is_none()
        );
        assert!(
            SkillsIdentityKey::new("other-token", "node")
                .unwrap()
                .verify(&signed)
                .is_none()
        );
        assert!(key.verify(&format!("{signed}x")).is_none());
        assert!(key.issue("user", "client", "Example", now).is_none());
    }
    #[test]
    fn client_update_permission_is_opt_in_and_explicit_choices_persist() {
        let identity = serde_json::json!({
            "id": principal_key("fixture-subject", "fixture-client"),
            "client_id": "fixture-client",
            "display_name": "Fixture User"
        });
        let legacy = serde_json::json!({"client": identity, "grants": []});
        let read_only: ClientAccess = serde_json::from_value(legacy.clone()).unwrap();
        assert!(!read_only.updates_enabled);

        let mut allowed = legacy;
        allowed["updates_enabled"] = serde_json::json!(true);
        let explicitly_enabled: ClientAccess = serde_json::from_value(allowed).unwrap();
        assert!(explicitly_enabled.updates_enabled);
        let serialized = serde_json::to_value(explicitly_enabled).unwrap();
        assert_eq!(serialized["updates_enabled"], true);
    }

    #[test]
    fn scopes_do_not_grant_parent_or_sibling_authority() {
        let skill = GrantScope::skill("source", "package", "skill");
        assert!(GrantScope::default().covers(&skill));
        assert!(GrantScope::source("source").covers(&skill));
        assert!(!skill.covers(&GrantScope::source("source")));
        assert!(!skill.covers(&GrantScope::skill("source", "package", "other")));
        assert!(
            !SkillGrant {
                permission: SkillPermission::Activate,
                scope: skill
            }
            .valid()
        );
    }
}
