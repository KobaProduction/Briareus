//! Authentication and response contracts belong to this Hand.
use briareus_git::runtime::{AccountAdapter, AccountProbe, AccountPublic, ProbeAuth};
use serde_json::Value;

#[derive(Debug)]
pub struct GitHubAccounts;

impl AccountAdapter for GitHubAccounts {
    fn verify_on_write(&self) -> bool {
        true
    }

    fn provider(&self) -> &'static str {
        "github"
    }

    fn accepts(&self, account: &AccountPublic) -> bool {
        account.provider == self.provider()
            && account.base_url == "https://api.github.com"
            && account.verify_tls
            && account.ca_cert_pem.is_none()
            && self.probe(&account.auth_type).is_some()
            && (account.auth_type != "github_app" || app_id(account).is_some())
    }

    fn probe(&self, auth_type: &str) -> Option<AccountProbe> {
        let (path, auth) = match auth_type {
            "github_app" => ("/app", ProbeAuth::GitHubApp),
            "github_token" => ("/user", ProbeAuth::Bearer),
            _ => return None,
        };
        Some(AccountProbe { path, auth })
    }

    fn verified(&self, account: &AccountPublic, response: &Value) -> bool {
        match account.auth_type.as_str() {
            "github_app" => {
                app_id(account).is_some_and(|id| response["id"].as_u64() == Some(id))
                    && nonempty(&response["slug"])
            }
            "github_token" => nonempty(&response["login"]),
            _ => false,
        }
    }
}

fn app_id(account: &AccountPublic) -> Option<u64> {
    account
        .external_id
        .as_deref()?
        .parse()
        .ok()
        .filter(|n| *n > 0)
}
fn nonempty(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(auth: &str) -> AccountPublic {
        serde_json::from_value(json!({
            "id":"00000000-0000-4000-8000-000000000001","alias":"user","provider":"github",
            "auth_type":auth,"base_url":"https://api.github.com","external_id":"123",
            "verify_tls":true,"ca_cert_pem":null,"enabled":true,"revision":1,
            "created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z"
        }))
        .unwrap()
    }

    #[test]
    fn token_and_app_probes_cannot_be_interchanged() {
        let a = GitHubAccounts;
        let token = fixture("github_token");
        let app = fixture("github_app");
        assert_eq!(
            a.probe(&token.auth_type).unwrap(),
            AccountProbe {
                path: "/user",
                auth: ProbeAuth::Bearer
            }
        );
        assert_eq!(
            a.probe(&app.auth_type).unwrap(),
            AccountProbe {
                path: "/app",
                auth: ProbeAuth::GitHubApp
            }
        );
        assert!(a.probe("private_token").is_none());
    }

    #[test]
    fn replies_and_origins_are_bound_to_the_account() {
        let a = GitHubAccounts;
        let mut token = fixture("github_token");
        let app = fixture("github_app");
        assert!(a.accepts(&token) && a.accepts(&app));
        assert!(a.verified(&token, &json!({"login":"alice"})));
        assert!(a.verified(&app, &json!({"slug":"bot","id":123})));
        assert!(!a.verified(&app, &json!({"slug":"bot","id":124})));
        assert!(!a.verified(&app, &json!({"login":"alice"})));
        token.base_url = "https://other.invalid".into();
        assert!(!a.accepts(&token));
    }
}
