use super::GitHub;
use briareus_hand_core::{HandError, JsonHttp, ResolvedAccount};
use reqwest::Method;
use serde_json::{Value, json};

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn installation_ids(items: &[Value], ids: &mut Vec<u64>) -> Result<(), HandError> {
    for item in items {
        ids.push(
            item["id"]
                .as_u64()
                .filter(|id| *id > 0)
                .ok_or(HandError::InvalidResponse)?,
        );
    }
    Ok(())
}

fn token_email(user: &Value, login: &str) -> Result<String, HandError> {
    let email = string(&user["email"]).trim();
    if !email.is_empty() {
        return Ok(email.into());
    }
    let id = user["id"].as_u64().unwrap_or_default();
    if id == 0 {
        return Err(HandError::InvalidResponse);
    }
    Ok(format!("{id}+{login}@users.noreply.github.com"))
}

fn user_identity(user: &Value) -> Result<Value, HandError> {
    let login = string(&user["login"]).trim();
    if login.is_empty() {
        return Err(HandError::InvalidResponse);
    }
    let display = string(&user["name"]).trim();
    let name = if display.is_empty() { login } else { display };
    let id = user["id"].as_u64().unwrap_or_default();
    let kind = user["type"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or("User");
    let email = token_email(user, login)?;
    Ok(json!({"source":"github_token","display_name":name,
        "login":login,"id":id,"type":kind,"name":name,"email":email}))
}

fn confirmed_bot_id(bot: &Value) -> Result<u64, HandError> {
    bot["id"]
        .as_u64()
        .filter(|id| *id > 0)
        .ok_or(HandError::InvalidResponse)
}

async fn installation_page(jwt: &JsonHttp, page: usize) -> Result<Vec<Value>, HandError> {
    let response = jwt
        .json(
            Method::GET,
            &["app", "installations"],
            &[("per_page", "100"), ("page", &page.to_string())],
            None,
        )
        .await?;
    Ok(response
        .as_array()
        .ok_or(HandError::InvalidResponse)?
        .clone())
}

fn bot_identity(app: &Value, bot: &Value, account: &ResolvedAccount) -> Result<Value, HandError> {
    let slug = string(&app["slug"]).trim();
    if slug.is_empty() {
        return Err(HandError::InvalidResponse);
    }
    let id = confirmed_bot_id(bot)?;
    let login = format!("{slug}[bot]");
    let display = string(&app["name"]).trim();
    let name = if display.is_empty() { slug } else { display };
    let kind = bot["type"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or("Bot");
    Ok(
        json!({"source":"current_agent_app","app_id":account.external_id,"slug":slug,
        "display_name":name,"login":login,"id":id,"type":kind,"name":name,
        "email":format!("{id}+{login}@users.noreply.github.com")}),
    )
}

impl GitHub {
    async fn app_identity(
        &self,
        account: &ResolvedAccount,
        http: &JsonHttp,
    ) -> Result<Value, HandError> {
        let jwt = self.jwt_client(account)?;
        let app = jwt.json(Method::GET, &["app"], &[], None).await?;
        let slug = string(&app["slug"]).trim();
        if slug.is_empty() {
            return Err(HandError::InvalidResponse);
        }
        let login = format!("{slug}[bot]");
        let bot = http
            .json(Method::GET, &["users", &login], &[], None)
            .await?;
        bot_identity(&app, &bot, account)
    }

    async fn app_repository_client(
        &self,
        account: &ResolvedAccount,
        owner: &str,
        repo: &str,
    ) -> Result<JsonHttp, HandError> {
        let jwt = self.jwt_client(account)?;
        let id = super::repository_installation(&jwt, owner, repo).await?;
        self.installation_client(account, &jwt, id).await
    }
}
impl GitHub {
    pub(super) async fn installations(&self, jwt: &JsonHttp) -> Result<Vec<u64>, HandError> {
        let mut ids = Vec::new();
        for page in 1..=1000 {
            let items = installation_page(jwt, page).await?;
            installation_ids(&items, &mut ids)?;
            if items.len() < 100 {
                return Ok(ids);
            }
        }
        Err(HandError::Invalid(
            "installation pagination limit exceeded".into(),
        ))
    }
    pub(super) async fn identity(
        &self,
        account: &ResolvedAccount,
        http: &JsonHttp,
    ) -> Result<Value, HandError> {
        match account.auth_type.as_str() {
            "github_token" => user_identity(&http.json(Method::GET, &["user"], &[], None).await?),
            "github_app" => self.app_identity(account, http).await,
            _ => Err(HandError::Forbidden),
        }
    }
    pub(super) async fn git_signature(
        &self,
        account: &ResolvedAccount,
        http: &JsonHttp,
    ) -> Result<Value, HandError> {
        let identity = self.identity(account, http).await?;
        Ok(json!({"name":identity["name"],"email":identity["email"]}))
    }
    pub(super) async fn selected_repository_client(
        &self,
        account: &ResolvedAccount,
        owner: &str,
        repo: &str,
    ) -> Result<JsonHttp, HandError> {
        match account.auth_type.as_str() {
            "github_token" => self.scoped_client(account, "user_token", account.credential.trim()),
            "github_app" => self.app_repository_client(account, owner, repo).await,
            _ => Err(HandError::Forbidden),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_provider_id_cannot_invent_email() {
        assert!(token_email(&json!({}), "actor").is_err());
        assert_eq!(
            token_email(&json!({"id":4}), "actor").unwrap(),
            "4+actor@users.noreply.github.com"
        );
        assert_eq!(
            token_email(&json!({"email":"a@example.test"}), "actor").unwrap(),
            "a@example.test"
        );
    }

    #[test]
    fn bot_identity_requires_confirmed_id() {
        let app = json!({"slug":"example","name":"Example"});
        let account: ResolvedAccount = serde_json::from_value(json!({
            "id":"a","alias":"a","provider":"github","auth_type":"github_app",
            "base_url":"https://api.github.com","credential":"local",
            "ca_cert_pem":null,"external_id":"123","enabled":true,"verify_tls":true
        }))
        .unwrap();
        assert!(bot_identity(&app, &json!({"id":0}), &account).is_err());
    }
}
