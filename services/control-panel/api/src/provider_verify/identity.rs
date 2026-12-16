//! Read-only automatic Git author preview. User overrides never feed provider verification.
use super::transport::bounded_json;
use crate::{
    accounts::{AuthType, Provider},
    policies::CommitIdentity,
};
use serde_json::Value;
use std::time::Duration;

// Preview the automatic identity, never the administrator's override. Keep
// these projections aligned with the GitHub/GitLab local Git signature rules.
fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default().trim()
}
fn checked_identity(name: &str, email: &str) -> Option<CommitIdentity> {
    if name.is_empty() || email.is_empty() {
        return None;
    }
    CommitIdentity {
        name: name.into(),
        email: email.into(),
    }
    .normalized()
    .ok()
}
pub(super) fn github_user_identity(user: &Value) -> Option<CommitIdentity> {
    let login = string(&user["login"]);
    if login.is_empty() {
        return None;
    }
    let name = string(&user["name"]);
    let name = if name.is_empty() { login } else { name };
    let email = string(&user["email"]);
    if !email.is_empty() {
        return checked_identity(name, email);
    }
    let id = user["id"].as_u64().filter(|id| *id > 0)?;
    checked_identity(name, &format!("{id}+{login}@users.noreply.github.com"))
}
pub(super) fn github_bot_identity(app: &Value, bot: &Value) -> Option<CommitIdentity> {
    let slug = string(&app["slug"]);
    if slug.is_empty() {
        return None;
    }
    let login = format!("{slug}[bot]");
    // The application ID is not the bot user's ID. Require the exact bot.
    if !string(&bot["login"]).eq_ignore_ascii_case(&login) {
        return None;
    }
    let id = bot["id"].as_u64().filter(|id| *id > 0)?;
    let name = string(&app["name"]);
    checked_identity(
        if name.is_empty() { slug } else { name },
        &format!("{id}+{login}@users.noreply.github.com"),
    )
}
pub(super) fn gitlab_user_identity(user: &Value) -> Option<CommitIdentity> {
    let username = string(&user["username"]);
    if username.is_empty() {
        return None;
    }
    let name = string(&user["name"]);
    let name = if name.is_empty() { username } else { name };
    let email = ["commit_email", "email", "public_email"]
        .iter()
        .map(|key| string(&user[*key]))
        .find(|value| !value.is_empty())?;
    checked_identity(name, email)
}
fn github_bot_url(app: &Value) -> Option<reqwest::Url> {
    let slug = string(&app["slug"]);
    if slug.is_empty() || slug.len() > 128 || slug.chars().any(char::is_control) {
        return None;
    }
    let mut url = reqwest::Url::parse("https://api.github.com/").ok()?;
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .push("users")
        .push(&format!("{slug}[bot]"));
    Some(url)
}

async fn github_app_identity(http: &reqwest::Client, app: &Value) -> Option<CommitIdentity> {
    let url = github_bot_url(app)?;
    // Public, read-only bot lookup; never send the App JWT or stored key.
    // Failure does not negate successful App authentication.
    let request = http
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2026-03-10")
        .timeout(Duration::from_secs(4));
    let bot = bounded_json(request, AuthType::GithubApp).await.ok()?;
    github_bot_identity(app, &bot)
}

pub(super) async fn default_commit_identity(
    http: &reqwest::Client,
    account: &crate::accounts::AccountPublic,
    response: &Value,
) -> Option<CommitIdentity> {
    match (account.provider, account.auth_type) {
        (Provider::Github, AuthType::GithubApp) => github_app_identity(http, response).await,
        (Provider::Github, _) => github_user_identity(response),
        (Provider::Gitlab, AuthType::JobToken) => None,
        (Provider::Gitlab, _) => gitlab_user_identity(response),
        _ => None,
    }
}
