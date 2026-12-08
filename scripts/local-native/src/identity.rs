//! Strictly local ZITADEL test issuer provisioning, with no production issuer access.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{
    blocking::Client,
    header::{AUTHORIZATION, CONTENT_TYPE, HOST, HeaderValue},
    redirect::Policy,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    time::Duration,
};
use url::Url;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApiItem {
    pub id: String,
    pub name: String,
    pub role_keys: Vec<String>,
}
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ApiReply {
    pub id: String,
    pub client_id: String,
    pub items: Vec<ApiItem>,
    pub organization_id: String,
    pub public_client: bool,
}
impl std::fmt::Debug for ApiReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiReply")
            .field("id", &self.id)
            .field("client_id", &self.client_id)
            .field("items", &self.items)
            .field("organization_id", &self.organization_id)
            .field("public_client", &self.public_client)
            .finish()
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct BootstrapState {
    pub project_id: String,
    pub subject: String,
    pub app_id: String,
    pub client_id: String,
}

fn field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}
pub fn parse_reply(body: &Value) -> Result<ApiReply> {
    let Value::Object(object) = body else {
        bail!("Provider response must be JSON object");
    };
    let result = object.get("result").cloned().unwrap_or_else(|| json!([]));
    let items = result
        .as_array()
        .context("Provider search response is invalid")?;
    let mut records = Vec::new();
    for item in items {
        let roles = item.get("roleKeys").cloned().unwrap_or_else(|| json!([]));
        let roles = roles
            .as_array()
            .context("Provider role keys must be an array")?;
        let roles: Vec<String> = roles
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_owned)
                    .context("Provider role keys must be strings")
            })
            .collect::<Result<_>>()?;
        let id = field(item, "id");
        records.push(ApiItem {
            id: if id.is_empty() {
                field(item, "userId")
            } else {
                id
            },
            name: ["name", "userName", "key"]
                .into_iter()
                .map(|key| field(item, key))
                .find(|value| !value.is_empty())
                .unwrap_or_default(),
            role_keys: roles,
        });
    }
    let id = ["id", "userId", "appId"]
        .into_iter()
        .map(|key| field(body, key))
        .find(|value| !value.is_empty())
        .unwrap_or_default();
    Ok(ApiReply {
        id,
        client_id: field(body, "clientId"),
        items: records,
        organization_id: field(&body["org"], "id"),
        public_client: body["app"]["oidcConfig"]["authMethodType"].as_str()
            == Some("OIDC_AUTH_METHOD_TYPE_NONE"),
    })
}
pub fn issuer_host(issuer: &str) -> Result<String> {
    let url = Url::parse(issuer).context("Malformed local issuer")?;
    let host = url
        .host_str()
        .context("Local issuer is missing a hostname")?;
    ensure!(
        url.scheme() == "http"
            && host.ends_with(".localhost")
            && url.port() == Some(18081)
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "Bootstrap is restricted to the isolated local identity issuer"
    );
    Ok(format!("{host}:18081"))
}

pub trait IdentityApi {
    fn request(&mut self, path: &str, payload: &Value, method: &str) -> Result<ApiReply>;

    fn find(&mut self, path: &str, query: &str, name: &str) -> Result<String> {
        let key = if query == "nameQuery" {
            "name"
        } else {
            "userName"
        };
        let mut term = serde_json::Map::new();
        term.insert(key.into(), json!(name));
        term.insert("method".into(), json!("TEXT_QUERY_METHOD_EQUALS"));
        let mut condition = serde_json::Map::new();
        condition.insert(query.into(), Value::Object(term));
        let request = json!({"queries":[Value::Object(condition)]});
        let reply = self.request(path, &request, "POST")?;
        ensure!(
            reply.items.len() <= 1,
            "Ambiguous existing local identity resource; refusing replacement"
        );
        Ok(reply
            .items
            .first()
            .map_or_else(String::new, |i| i.id.clone()))
    }
}

pub struct LocalIdentityApi {
    client: Client,
    host: HeaderValue,
    token: HeaderValue,
}
impl LocalIdentityApi {
    pub fn new(issuer: &str, token: &str) -> Result<Self> {
        ensure!(!token.is_empty(), "Missing isolated local bootstrap PAT");
        let host = issuer_host(issuer)?;
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(20))
            .build()?;
        Ok(Self {
            client,
            host: HeaderValue::from_str(&host)?,
            token: HeaderValue::from_str(&format!("Bearer {token}"))?,
        })
    }
}
impl IdentityApi for LocalIdentityApi {
    fn request(&mut self, path: &str, payload: &Value, method: &str) -> Result<ApiReply> {
        ensure!(
            path.starts_with('/')
                && !path.starts_with("//")
                && !path.contains("://")
                && !path.contains('#'),
            "Unsafe local issuer resource path"
        );
        let url = format!("http://127.0.0.1:18081{path}");
        let mut req = match method {
            "POST" => self.client.post(url).json(payload),
            "PUT" => self.client.put(url).json(payload),
            "GET" => self.client.get(url),
            _ => bail!("Unsupported local issuer HTTP method"),
        };
        req = req
            .header(HOST, self.host.clone())
            .header(AUTHORIZATION, self.token.clone())
            .header(CONTENT_TYPE, "application/json");
        let reply = req
            .send()
            .with_context(|| format!("Local identity issuer unavailable: {method} {path}"))?;
        ensure!(
            reply.status().is_success(),
            "Local identity API rejected {method} {path}: HTTP {}",
            reply.status().as_u16()
        );
        parse_reply(
            &reply
                .json::<Value>()
                .context("Invalid local identity API response")?,
        )
    }
}

pub fn secure_random(size: usize) -> Result<Vec<u8>> {
    let mut data = vec![0u8; size];
    getrandom::fill(&mut data)?;
    Ok(data)
}
pub fn token(size: usize) -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(secure_random(size)?))
}
pub fn hex_secret(size: usize) -> Result<String> {
    Ok(hex::encode(secure_random(size)?))
}

pub fn write_private(path: &Path, body: &[u8]) -> Result<()> {
    let parent = path.parent().context("Private state has no directory")?;
    fs::create_dir_all(parent)?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        ensure!(
            !meta.file_type().is_symlink(),
            "Refusing to overwrite state symlink"
        );
    }
    let tmp = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        hex_secret(12)?
    ));
    let mut stream = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| {
        stream.write_all(body)?;
        stream.sync_all()?;
        fs::rename(&tmp, path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok::<(), anyhow::Error>(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
pub fn load_state(path: &Path) -> Result<BootstrapState> {
    if !path.exists() {
        return Ok(BootstrapState::default());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
pub fn save_state(path: &Path, state: &BootstrapState) -> Result<()> {
    write_private(path, &serde_json::to_vec_pretty(state)?)
}

pub fn provision_project(api: &mut impl IdentityApi, state: &BootstrapState) -> Result<String> {
    let project = if !state.project_id.is_empty() {
        state.project_id.clone()
    } else {
        api.find(
            "/management/v1/projects/_search",
            "nameQuery",
            "Briareus Local",
        )?
    };
    let project = if project.is_empty() {
        api.request(
            "/management/v1/projects",
            &json!({"name":"Briareus Local"}),
            "POST",
        )?
        .id
    } else {
        project
    };
    ensure!(
        !project.is_empty(),
        "Local identity project creation failed"
    );
    api.request(
        &format!("/management/v1/projects/{project}"),
        &json!({"name":"Briareus Local","projectRoleAssertion":true,"projectRoleCheck":false}),
        "PUT",
    )?;
    Ok(project)
}

pub fn provision_subject(
    api: &mut impl IdentityApi,
    state: &BootstrapState,
    dir: &Path,
) -> Result<String> {
    if !state.subject.is_empty() {
        api.request(
            &format!("/management/v1/users/{}", state.subject),
            &Value::Null,
            "GET",
        )?;
        return Ok(state.subject.clone());
    }
    let existing = api.find(
        "/management/v1/users/_search",
        "userNameQuery",
        "briareus-local-admin",
    )?;
    if !existing.is_empty() {
        return Ok(existing);
    }
    let password_path = dir.join("secrets/initial-admin-password");
    if !password_path.exists() {
        write_private(&password_path, format!("Bri1!{}", token(24)?).as_bytes())?;
    }
    let password = fs::read_to_string(password_path)?;
    let reply = api.request(
        "/v2/users/human",
        &json!({
            "username":"briareus-local-admin",
            "profile":{"givenName":"Briareus","familyName":"Local Admin"},
            "email":{"email":"admin@briareus.localhost","isVerified":true},
            "password":{"password": password,"changeRequired":false},
        }),
        "POST",
    )?;
    ensure!(
        !reply.id.is_empty(),
        "ZITADEL did not return a local human subject"
    );
    Ok(reply.id)
}

pub fn provision_client(
    api: &mut impl IdentityApi,
    state: &BootstrapState,
    public_url: &str,
) -> Result<BootstrapState> {
    ensure!(
        public_url == "http://localhost:18080",
        "Only the isolated local public origin is supported"
    );
    if !state.client_id.is_empty() && !state.app_id.is_empty() {
        let existing = api.request(
            &format!(
                "/management/v1/projects/{}/apps/{}",
                state.project_id, state.app_id
            ),
            &Value::Null,
            "GET",
        )?;
        if existing.public_client {
            return Ok(state.clone());
        }
    }
    let base = format!("/management/v1/projects/{}/apps", state.project_id);
    if !api
        .find(
            &format!("{base}/_search"),
            "nameQuery",
            "Briareus Local Panel",
        )?
        .is_empty()
    {
        bail!("Local public OIDC client exists without matching saved state; refusing replacement");
    }
    let reply = api.request(
        &format!("{base}/oidc"),
        &json!({
            "name":"Briareus Local Panel",
            "redirectUris":[format!("{public_url}/admin/")],
            "responseTypes":["OIDC_RESPONSE_TYPE_CODE"],
            "grantTypes":["OIDC_GRANT_TYPE_AUTHORIZATION_CODE","OIDC_GRANT_TYPE_REFRESH_TOKEN"],
            "appType":"OIDC_APP_TYPE_USER_AGENT",
            "authMethodType":"OIDC_AUTH_METHOD_TYPE_NONE",
            "postLogoutRedirectUris":[format!("{public_url}/admin/")],
            "version":"OIDC_VERSION_1_0",
            "devMode":true,
            "accessTokenType":"OIDC_TOKEN_TYPE_JWT",
            "accessTokenRoleAssertion":true,
        }),
        "POST",
    )?;
    ensure!(
        !reply.id.is_empty() && !reply.client_id.is_empty(),
        "ZITADEL did not return a complete local public OIDC client"
    );
    Ok(BootstrapState {
        project_id: state.project_id.clone(),
        subject: state.subject.clone(),
        app_id: reply.id,
        client_id: reply.client_id,
    })
}

pub fn provision_roles(api: &mut impl IdentityApi, state: &BootstrapState) -> Result<()> {
    let path = format!("/management/v1/projects/{}/roles", state.project_id);
    let known = api.request(&format!("{path}/_search"), &json!({}), "POST")?;
    if !known.items.iter().any(|item| item.name == "localhost") {
        api.request(
            &path,
            &json!({"roleKey":"localhost","displayName":"localhost"}),
            "POST",
        )?;
    }
    let existing = api.request(
        "/management/v1/users/grants/_search",
        &json!({
            "queries":[
                {"projectIdQuery":{"projectId":state.project_id}},
                {"userIdQuery":{"userId":state.subject}},
            ]
        }),
        "POST",
    )?;
    let grant = format!("/management/v1/users/{}/grants", state.subject);
    if let Some(item) = existing.items.first() {
        if item
            .role_keys
            .iter()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>()
            != std::collections::BTreeSet::from(["localhost"])
        {
            api.request(
                &format!("{grant}/{}", item.id),
                &json!({"roleKeys":["localhost"]}),
                "PUT",
            )?;
        }
    } else {
        api.request(
            &grant,
            &json!({
                "projectId":state.project_id,
                "roleKeys":["localhost"],
            }),
            "POST",
        )?;
    }
    Ok(())
}

pub fn bootstrap(dir: &Path, issuer: &str, public_url: &str) -> Result<()> {
    ensure!(
        public_url == "http://localhost:18080",
        "Bootstrap supports only the isolated local origin"
    );
    issuer_host(issuer)?;
    let pat = dir.join("zitadel-bootstrap/admin.pat");
    ensure!(
        pat.is_file(),
        "Start isolated local ZITADEL first; bootstrap PAT is not available"
    );
    let mut api = LocalIdentityApi::new(issuer, fs::read_to_string(&pat)?.trim())?;
    let state_path = dir.join("identity-state.json");
    let mut state = load_state(&state_path)?;
    state.project_id = provision_project(&mut api, &state)?;
    save_state(&state_path, &state)?;
    state.subject = provision_subject(&mut api, &state, dir)?;
    save_state(&state_path, &state)?;
    state = provision_client(&mut api, &state, public_url)?;
    save_state(&state_path, &state)?;
    let org = api
        .request("/management/v1/orgs/me", &Value::Null, "GET")?
        .organization_id;
    ensure!(
        !org.is_empty(),
        "ZITADEL did not identify the local organization"
    );
    provision_roles(&mut api, &state)?;
    write_private(&dir.join("identity.env"), format!(
        "OIDC_ISSUER_URL={issuer}\nOIDC_CLIENT_ID={}\nOIDC_AUDIENCE={}\nBRIAREUS_NODE_ID=localhost\nOIDC_ROLES_ORGANIZATION_ID={org}\nSERVICE_URL_GATEWAY={public_url}\n",
        state.client_id, state.project_id
    ).as_bytes())?;
    println!("Local ZITADEL project, roles and public PKCE client are provisioned.");
    println!(
        "Credentials remain in the ignored local state directory; no secret values were printed."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    struct Fake(VecDeque<(String, String, ApiReply)>);
    impl IdentityApi for Fake {
        fn request(&mut self, path: &str, _body: &Value, method: &str) -> Result<ApiReply> {
            let (expected_method, expected_path, response) =
                self.0.pop_front().context("Unexpected identity request")?;
            ensure!(
                method == expected_method && path == expected_path,
                "Wrong request to local identity API: {method} {path}"
            );
            Ok(response)
        }
    }
    #[test]
    fn rejects_nonlocal_issuer_without_connecting() {
        for url in [
            "https://auth.briareus.localhost:18081",
            "http://auth.example.com:18081",
            "http://auth.briareus.localhost:18082",
            "http://auth.briareus.localhost:18081/path",
            "http://someone@auth.briareus.localhost:18081",
            "http://auth.briareus.localhost:18081/?token=secret",
        ] {
            assert!(issuer_host(url).is_err(), "{url}");
        }
        assert_eq!(
            issuer_host("http://auth.briareus.localhost:18081").unwrap(),
            "auth.briareus.localhost:18081"
        );
    }
    #[test]
    fn parser_rejects_bad_provider_search_and_grant_roles() {
        assert!(parse_reply(&json!([])).is_err());
        assert!(parse_reply(&json!({"result":{}})).is_err());
        assert!(parse_reply(&json!({"result":[{"id":"grant","roleKeys":true}]})).is_err());
        assert_eq!(
            parse_reply(&json!({"id":"app","clientId":"public"}))
                .unwrap()
                .id,
            "app"
        );
    }
    #[test]
    fn known_public_client_never_creates_a_second_identity() {
        let state = BootstrapState {
            project_id: "project".into(),
            app_id: "old-app".into(),
            client_id: "old-public".into(),
            ..Default::default()
        };
        let mut api = Fake(VecDeque::from([(
            "GET".into(),
            "/management/v1/projects/project/apps/old-app".into(),
            ApiReply {
                public_client: true,
                ..Default::default()
            },
        )]));
        assert_eq!(
            provision_client(&mut api, &state, "http://localhost:18080").unwrap(),
            state
        );
        assert!(api.0.is_empty());
    }
    #[test]
    fn configured_project_does_not_require_new_id_and_roles_stay_checked_by_application() {
        let mut api = Fake(VecDeque::from([(
            "PUT".into(),
            "/management/v1/projects/project".into(),
            ApiReply::default(),
        )]));
        let project = provision_project(
            &mut api,
            &BootstrapState {
                project_id: "project".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(project, "project");
        assert!(api.0.is_empty());
    }
    #[test]
    fn existing_role_grant_is_not_rewritten() {
        let mut api = Fake(VecDeque::from([
            (
                "POST".into(),
                "/management/v1/projects/project/roles/_search".into(),
                ApiReply {
                    items: vec![ApiItem {
                        name: "localhost".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ),
            (
                "POST".into(),
                "/management/v1/users/grants/_search".into(),
                ApiReply {
                    items: vec![ApiItem {
                        id: "grant".into(),
                        role_keys: vec!["localhost".into()],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ),
        ]));
        provision_roles(
            &mut api,
            &BootstrapState {
                project_id: "project".into(),
                subject: "human".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(api.0.is_empty());
    }
    #[test]
    fn dynamic_search_keys_use_provider_wire_names_not_static_variable_names() {
        #[derive(Default)]
        struct Inspect(Option<Value>);
        impl IdentityApi for Inspect {
            fn request(&mut self, _path: &str, body: &Value, method: &str) -> Result<ApiReply> {
                assert_eq!(method, "POST");
                self.0 = Some(body.clone());
                Ok(ApiReply::default())
            }
        }
        let mut client = Inspect::default();
        client
            .find("/users/_search", "userNameQuery", "briareus-local-admin")
            .unwrap();
        let body = client.0.unwrap();
        assert_eq!(
            body["queries"][0]["userNameQuery"]["userName"],
            "briareus-local-admin"
        );
        assert!(body["queries"][0].get("query").is_none());
        assert!(body["queries"][0]["userNameQuery"].get("key").is_none());
    }

    #[test]
    fn state_is_private_atomic_and_preserves_exact_fields() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("identity-state.json");
        let original = BootstrapState {
            project_id: "project".into(),
            client_id: "public".into(),
            ..Default::default()
        };
        save_state(&path, &original).unwrap();
        assert_eq!(load_state(&path).unwrap(), original);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(token(48).unwrap().len(), 64);
        assert_eq!(hex_secret(16).unwrap().len(), 32);
    }
}
