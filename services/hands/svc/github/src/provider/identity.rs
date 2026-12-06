use super::GitHub;
use briareus_hand_core::{HandError, JsonHttp, ResolvedAccount};
use reqwest::Method;
use serde_json::{Value, json};

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
impl GitHub {
    pub(super) async fn installations(&self, jwt: &JsonHttp) -> Result<Vec<u64>, HandError> {
        let mut ids = Vec::new();
        for page in 1..=1000 {
            let r = jwt
                .json(
                    Method::GET,
                    &["app", "installations"],
                    &[("per_page", "100"), ("page", &page.to_string())],
                    None,
                )
                .await?;
            let items = r.as_array().ok_or(HandError::InvalidResponse)?;
            for item in items {
                ids.push(
                    item["id"]
                        .as_u64()
                        .filter(|id| *id > 0)
                        .ok_or(HandError::InvalidResponse)?,
                );
            }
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
            "github_token" => {
                let r = http.json(Method::GET, &["user"], &[], None).await?;
                let login = string(&r["login"]).trim();
                if login.is_empty() {
                    return Err(HandError::InvalidResponse);
                }
                let name = string(&r["name"]).trim();
                let name = if name.is_empty() { login } else { name };
                let id = r["id"].as_u64().unwrap_or_default();
                let email = string(&r["email"]).trim();
                let email = if email.is_empty() {
                    if id == 0 {
                        return Err(HandError::InvalidResponse);
                    }
                    format!("{id}+{login}@users.noreply.github.com")
                } else {
                    email.to_owned()
                };
                let kind = r["type"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .unwrap_or("User");
                Ok(
                    json!({"source":"github_token","display_name":name,"login":login,"id":id,"type":kind,"name":name,"email":email}),
                )
            }
            "github_app" => {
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
                let id = bot["id"]
                    .as_u64()
                    .filter(|id| *id > 0)
                    .ok_or(HandError::InvalidResponse)?;
                let display = string(&app["name"]).trim();
                let display = if display.is_empty() { slug } else { display };
                let kind = bot["type"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .unwrap_or("Bot");
                Ok(
                    json!({"source":"current_agent_app","app_id":account.external_id,"slug":slug,"display_name":display,"login":login,"id":id,"type":kind,"name":display,"email":format!("{id}+{login}@users.noreply.github.com")}),
                )
            }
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
            "github_app" => {
                let jwt = self.jwt_client(account)?;
                let result = jwt
                    .json(
                        Method::GET,
                        &["repos", owner, repo, "installation"],
                        &[],
                        None,
                    )
                    .await?;
                self.installation_client(
                    account,
                    &jwt,
                    result["id"].as_u64().ok_or(HandError::InvalidResponse)?,
                )
                .await
            }
            _ => Err(HandError::Forbidden),
        }
    }
}
