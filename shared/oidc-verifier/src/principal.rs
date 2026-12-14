//! Post-signature (or active-introspection) OIDC principal admission.
//! This module validates claims only; cryptographic and provider trust checks
//! remain with the selected verifier and never depend on Control Panel.
use super::{CONFIG, OidcSettings, RolesFormat, TokenError, VerifiedPrincipal};
use serde_json::{Map, Value};
use std::{
    collections::BTreeSet,
    time::{SystemTime, UNIX_EPOCH},
};

const INVALID_ISSUER: TokenError = TokenError {
    reason: "invalid_issuer",
};
const INVALID_AUDIENCE: TokenError = TokenError {
    reason: "invalid_audience",
};
const EXPIRED: TokenError = TokenError { reason: "expired" };
const NOT_YET_VALID: TokenError = TokenError {
    reason: "not_yet_valid",
};
const MISSING_GRANT: TokenError = TokenError {
    reason: "missing_grant",
};

struct PrincipalClaims<'a> {
    fields: &'a Map<String, Value>,
    policy: &'a OidcSettings,
}

struct PrincipalProfile {
    username: String,
    display_name: String,
    scopes: Vec<String>,
}

impl<'a> PrincipalClaims<'a> {
    fn new(value: &'a Value, policy: &'a OidcSettings) -> Result<Self, TokenError> {
        Ok(Self {
            fields: value.as_object().ok_or(CONFIG)?,
            policy,
        })
    }

    fn verify_issuer(&self) -> Result<(), TokenError> {
        if self.fields.get("iss").and_then(Value::as_str) == Some(self.policy.issuer.as_str()) {
            Ok(())
        } else {
            Err(INVALID_ISSUER)
        }
    }

    fn verify_audience(&self) -> Result<(), TokenError> {
        let expected = self.policy.audience.as_str();
        let accepted = match self.fields.get("aud") {
            Some(Value::String(audience)) => audience == expected,
            Some(Value::Array(audiences)) => {
                audiences.iter().all(Value::is_string)
                    && audiences
                        .iter()
                        .any(|value| value.as_str() == Some(expected))
            }
            _ => false,
        };
        if accepted {
            Ok(())
        } else {
            Err(INVALID_AUDIENCE)
        }
    }

    fn numeric_time_claim(&self, name: &str) -> Result<u64, TokenError> {
        self.fields.get(name).and_then(Value::as_u64).ok_or(CONFIG)
    }

    fn has_invalid_not_before(&self, now: u64) -> bool {
        self.fields
            .get("nbf")
            .is_some_and(|value| value.as_u64().is_none_or(|nbf| nbf > now))
    }

    fn verify_lifetime(&self) -> Result<u64, TokenError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| CONFIG)?
            .as_secs();
        let expires_at = self.numeric_time_claim("exp")?;
        let issued_at = self.numeric_time_claim("iat")?;
        if expires_at <= now {
            return Err(EXPIRED);
        }
        if issued_at > now || self.has_invalid_not_before(now) {
            return Err(NOT_YET_VALID);
        }
        Ok(expires_at)
    }

    fn subject(&self) -> Result<&str, TokenError> {
        self.fields
            .get("sub")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or(CONFIG)
    }

    fn authorized_client(&self) -> Result<&str, TokenError> {
        let client = self
            .fields
            .get("client_id")
            .or_else(|| self.fields.get("azp"))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or(CONFIG)?;
        if self
            .fields
            .get("azp")
            .is_some_and(|value| value.as_str() != Some(client))
        {
            return Err(CONFIG);
        }
        Ok(client)
    }

    fn role_claim(&self) -> Result<&Value, TokenError> {
        let mut segments = self.policy.roles_claim_path.iter();
        let first = segments.next().ok_or(CONFIG)?;
        let mut value = self.fields.get(first).ok_or(MISSING_GRANT)?;
        for segment in segments {
            value = value.get(segment).ok_or(MISSING_GRANT)?;
        }
        Ok(value)
    }

    fn required_roles(&self) -> Result<Vec<String>, TokenError> {
        let value = self.role_claim()?;
        let roles = match self.policy.roles_format {
            RolesFormat::List => list_roles(value)?,
            RolesFormat::OrganizationGrants => {
                organization_roles(value, &self.policy.roles_organization_id)?
            }
        };
        if !roles.contains(&self.policy.required_role) {
            return Err(MISSING_GRANT);
        }
        Ok(roles.into_iter().collect())
    }

    fn profile(&self, subject: &str) -> Result<PrincipalProfile, TokenError> {
        let username = optional_string(
            self.fields
                .get("preferred_username")
                .or_else(|| self.fields.get("username")),
        )?;
        let username = if username.is_empty() {
            subject
        } else {
            username
        };
        let name = optional_string(self.fields.get("name"))?;
        let display_name = if name.is_empty() { username } else { name };
        let scope = optional_string(self.fields.get("scope"))?;
        Ok(PrincipalProfile {
            username: username.to_owned(),
            display_name: display_name.to_owned(),
            scopes: scope.split_whitespace().map(str::to_owned).collect(),
        })
    }
}

fn optional_string(value: Option<&Value>) -> Result<&str, TokenError> {
    match value {
        Some(value) => value.as_str().ok_or(CONFIG),
        None => Ok(""),
    }
}

fn list_roles(value: &Value) -> Result<BTreeSet<String>, TokenError> {
    value
        .as_array()
        .ok_or(MISSING_GRANT)?
        .iter()
        .map(|item| item.as_str().map(str::to_owned).ok_or(MISSING_GRANT))
        .collect()
}

fn organization_roles(
    value: &Value,
    organization_id: &str,
) -> Result<BTreeSet<String>, TokenError> {
    let mut granted = BTreeSet::new();
    match value {
        Value::Array(groups) => {
            for group in groups {
                collect_organization_roles(group, organization_id, &mut granted)?;
            }
        }
        Value::Object(_) => collect_organization_roles(value, organization_id, &mut granted)?,
        _ => {}
    }
    Ok(granted)
}

fn collect_organization_roles(
    group: &Value,
    organization_id: &str,
    granted: &mut BTreeSet<String>,
) -> Result<(), TokenError> {
    let entries = group.as_object().ok_or(MISSING_GRANT)?;
    for (role, organizations) in entries {
        let organizations = organizations.as_object().ok_or(MISSING_GRANT)?;
        if !organizations.values().all(Value::is_string) {
            return Err(MISSING_GRANT);
        }
        if organizations
            .get(organization_id)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty())
        {
            granted.insert(role.to_owned());
        }
    }
    Ok(())
}

pub(crate) fn verified_principal(
    claims: &Value,
    policy: &OidcSettings,
) -> Result<VerifiedPrincipal, TokenError> {
    let claims = PrincipalClaims::new(claims, policy)?;
    claims.verify_issuer()?;
    claims.verify_audience()?;
    let expires_at = claims.verify_lifetime()?;
    let subject = claims.subject()?;
    let client_id = claims.authorized_client()?;
    let roles = claims.required_roles()?;
    let profile = claims.profile(subject)?;
    Ok(VerifiedPrincipal {
        subject: subject.to_owned(),
        username: profile.username,
        display_name: profile.display_name,
        roles,
        client_id: client_id.to_owned(),
        expires_at,
        scopes: profile.scopes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings() -> OidcSettings {
        OidcSettings {
            issuer: "https://issuer.example/realm".into(),
            audience: "project".into(),
            required_role: "node".into(),
            roles_claim_path: vec!["roles".into()],
            roles_format: RolesFormat::List,
            roles_organization_id: String::new(),
            algorithms: vec!["RS256".into()],
        }
    }

    fn valid_claims(policy: &OidcSettings) -> Value {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        json!({
            "iss":policy.issuer.as_str(), "aud":[policy.audience.as_str(),"public-client"],
            "sub":"subject", "client_id":"client", "azp":"client",
            "iat":now-1, "exp":now+300, "roles":["node", "reader", "node"]
        })
    }

    fn rejection(claims: &Value, policy: &OidcSettings) -> &'static str {
        verified_principal(claims, policy).unwrap_err().reason
    }

    #[test]
    fn exact_issuer_and_nonmixed_audience_remain_required() {
        let policy = settings();
        let mut claims = valid_claims(&policy);
        claims["iss"] = json!("https://issuer.example/other");
        assert_eq!(rejection(&claims, &policy), "invalid_issuer");
        claims["iss"] = json!(policy.issuer);
        claims["aud"] = json!(["project", 7]);
        assert_eq!(rejection(&claims, &policy), "invalid_audience");
        claims["aud"] = json!("project");
        assert_eq!(
            verified_principal(&claims, &policy).unwrap().subject,
            "subject"
        );
    }

    #[test]
    fn expiry_and_not_before_distinguish_denial_reasons() {
        let policy = settings();
        let mut claims = valid_claims(&policy);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        claims["exp"] = json!(now - 1);
        assert_eq!(rejection(&claims, &policy), "expired");
        claims["exp"] = json!(now + 300);
        claims["nbf"] = json!("unknown");
        assert_eq!(rejection(&claims, &policy), "not_yet_valid");
        claims["nbf"] = json!(now + 60);
        assert_eq!(rejection(&claims, &policy), "not_yet_valid");
        claims["nbf"] = json!(now);
        assert!(verified_principal(&claims, &policy).is_ok());
    }

    #[test]
    fn client_identity_fallback_and_azp_conflicts_fail_closed() {
        let policy = settings();
        let mut claims = valid_claims(&policy);
        claims.as_object_mut().unwrap().remove("client_id");
        assert_eq!(
            verified_principal(&claims, &policy).unwrap().client_id,
            "client"
        );
        claims["client_id"] = Value::Null;
        assert_eq!(rejection(&claims, &policy), "invalid_claims");
        claims["client_id"] = json!("different");
        assert_eq!(rejection(&claims, &policy), "invalid_claims");
    }

    #[test]
    fn organization_grants_require_exact_nonempty_scoped_values() {
        let mut policy = settings();
        policy.roles_format = RolesFormat::OrganizationGrants;
        policy.roles_organization_id = "organization-a".into();
        let mut claims = valid_claims(&policy);
        claims["roles"] = json!({"node":{"organization-a":"granted"},"reader":{"other":"x"}});
        assert_eq!(
            verified_principal(&claims, &policy).unwrap().roles,
            vec!["node"]
        );
        claims["roles"] = json!({"node":{"organization-a":""}});
        assert_eq!(rejection(&claims, &policy), "missing_grant");
        claims["roles"] = json!([{"node":{"organization-a":"granted"}},{"bad":{"other":3}}]);
        assert_eq!(rejection(&claims, &policy), "missing_grant");
    }

    #[test]
    fn optional_profile_falls_back_to_subject_without_claim_leakage() {
        let policy = settings();
        let mut claims = valid_claims(&policy);
        claims["scope"] = json!("openid  offline_access ");
        let principal = verified_principal(&claims, &policy).unwrap();
        assert_eq!(principal.username, "subject");
        assert_eq!(principal.display_name, "subject");
        assert_eq!(principal.scopes, vec!["openid", "offline_access"]);
        assert_eq!(principal.roles, vec!["node", "reader"]);
        claims["preferred_username"] = json!(true);
        assert_eq!(rejection(&claims, &policy), "invalid_claims");
    }

    #[test]
    fn nested_role_path_does_not_accept_unscoped_or_missing_grants() {
        let mut policy = settings();
        policy.roles_claim_path = vec!["authorization".into(), "role_names".into()];
        let mut claims = valid_claims(&policy);
        assert_eq!(rejection(&claims, &policy), "missing_grant");
        claims["authorization"] = json!({"role_names":["node"]});
        assert_eq!(
            verified_principal(&claims, &policy).unwrap().roles,
            vec!["node"]
        );
    }
}
