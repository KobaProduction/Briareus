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
fn first_field(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .map(|key| field(value, key))
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

fn parse_roles(item: &Value) -> Result<Vec<String>> {
    let roles = item.get("roleKeys").cloned().unwrap_or_else(|| json!([]));
    let roles = roles
        .as_array()
        .context("Provider role keys must be an array")?;
    roles
        .iter()
        .map(|x| {
            x.as_str()
                .map(str::to_owned)
                .context("Provider role keys must be strings")
        })
        .collect()
}

fn parse_item(item: &Value) -> Result<ApiItem> {
    let role_keys = parse_roles(item)?;
    Ok(ApiItem {
        id: first_field(item, &["id", "userId"]),
        name: first_field(item, &["name", "userName", "key"]),
        role_keys,
    })
}

pub fn parse_reply(body: &Value) -> Result<ApiReply> {
    let Value::Object(object) = body else {
        bail!("Provider response must be JSON object");
    };
    let result = object.get("result").cloned().unwrap_or_else(|| json!([]));
    let items = result
        .as_array()
        .context("Provider search response is invalid")?;
    let records = items.iter().map(parse_item).collect::<Result<_>>()?;
    Ok(ApiReply {
        id: first_field(body, &["id", "userId", "appId"]),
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
        let reply = self.request(path, &search_request(query, name), "POST")?;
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

fn search_request(query: &str, name: &str) -> Value {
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
    json!({"queries":[Value::Object(condition)]})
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
impl LocalIdentityApi {
    fn request_builder(
        &self,
        path: &str,
        payload: &Value,
        method: &str,
    ) -> Result<reqwest::blocking::RequestBuilder> {
        ensure!(
            path.starts_with('/')
                && !path.starts_with("//")
                && !path.contains("://")
                && !path.contains('#'),
            "Unsafe local issuer resource path"
        );
        let url = format!("http://127.0.0.1:18081{path}");
        let req = match method {
            "POST" => self.client.post(url).json(payload),
            "PUT" => self.client.put(url).json(payload),
            "GET" => self.client.get(url),
            _ => bail!("Unsupported local issuer HTTP method"),
        };
        Ok(req
            .header(HOST, self.host.clone())
            .header(AUTHORIZATION, self.token.clone())
            .header(CONTENT_TYPE, "application/json"))
    }
}

impl IdentityApi for LocalIdentityApi {
    fn request(&mut self, path: &str, payload: &Value, method: &str) -> Result<ApiReply> {
        let req = self.request_builder(path, payload, method)?;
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
    let tmp = private_temp_path(path, parent)?;
    let mut stream = create_private_temp(&tmp)?;
    let result = publish_private(path, &tmp, &mut stream, body);
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
fn private_temp_path(path: &Path, parent: &Path) -> Result<std::path::PathBuf> {
    Ok(parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        hex_secret(12)?
    )))
}

fn create_private_temp(path: &Path) -> Result<fs::File> {
    Ok(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?)
}

fn publish_private(path: &Path, tmp: &Path, stream: &mut fs::File, body: &[u8]) -> Result<()> {
    stream.write_all(body)?;
    stream.sync_all()?;
    fs::rename(tmp, path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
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
    let project = find_local_project(api, state)?;
    api.request(
        &format!("/management/v1/projects/{project}"),
        &json!({"name":"Briareus Local","projectRoleAssertion":true,"projectRoleCheck":false}),
        "PUT",
    )?;
    Ok(project)
}

fn find_local_project(api: &mut impl IdentityApi, state: &BootstrapState) -> Result<String> {
    let mut project = state.project_id.clone();
    if project.is_empty() {
        project = api.find(
            "/management/v1/projects/_search",
            "nameQuery",
            "Briareus Local",
        )?;
    }
    if project.is_empty() {
        project = create_local_project(api)?;
    }
    ensure!(
        !project.is_empty(),
        "Local identity project creation failed"
    );
    Ok(project)
}

fn create_local_project(api: &mut impl IdentityApi) -> Result<String> {
    Ok(api
        .request(
            "/management/v1/projects",
            &json!({"name":"Briareus Local"}),
            "POST",
        )?
        .id)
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
    create_local_subject(api, dir)
}

fn create_local_subject(api: &mut impl IdentityApi, dir: &Path) -> Result<String> {
    let password = local_admin_password(dir)?;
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

fn local_admin_password(dir: &Path) -> Result<String> {
    let password_path = dir.join("secrets/initial-admin-password");
    if !password_path.exists() {
        write_private(&password_path, format!("Bri1!{}", token(24)?).as_bytes())?;
    }
    Ok(fs::read_to_string(password_path)?)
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
    if saved_public_client(api, state)? {
        return Ok(state.clone());
    }
    let base = format!("/management/v1/projects/{}/apps", state.project_id);
    require_unused_client_name(api, &base)?;
    create_local_client(api, state, public_url, &base)
}

fn require_unused_client_name(api: &mut impl IdentityApi, base: &str) -> Result<()> {
    let existing = api.find(
        &format!("{base}/_search"),
        "nameQuery",
        "Briareus Local Panel",
    )?;
    ensure!(
        existing.is_empty(),
        "Local public OIDC client exists without matching saved state; refusing replacement"
    );
    Ok(())
}

fn saved_public_client(api: &mut impl IdentityApi, state: &BootstrapState) -> Result<bool> {
    if state.client_id.is_empty() || state.app_id.is_empty() {
        return Ok(false);
    }
    let app = format!(
        "/management/v1/projects/{}/apps/{}",
        state.project_id, state.app_id
    );
    Ok(api.request(&app, &Value::Null, "GET")?.public_client)
}

fn create_local_client(
    api: &mut impl IdentityApi,
    state: &BootstrapState,
    public_url: &str,
    base: &str,
) -> Result<BootstrapState> {
    let reply = api.request(
        &format!("{base}/oidc"),
        &local_client_values(public_url),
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

fn local_client_values(public_url: &str) -> Value {
    json!({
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
    })
}

pub fn provision_roles(api: &mut impl IdentityApi, state: &BootstrapState) -> Result<()> {
    ensure_local_role(api, &state.project_id)?;
    ensure_local_grant(api, state)
}

fn ensure_local_role(api: &mut impl IdentityApi, project: &str) -> Result<()> {
    let path = format!("/management/v1/projects/{project}/roles");
    let known = api.request(&format!("{path}/_search"), &json!({}), "POST")?;
    if !known.items.iter().any(|item| item.name == "localhost") {
        api.request(
            &path,
            &json!({"roleKey":"localhost","displayName":"localhost"}),
            "POST",
        )?;
    }
    Ok(())
}

fn ensure_local_grant(api: &mut impl IdentityApi, state: &BootstrapState) -> Result<()> {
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
    set_local_grant(api, state, existing.items.first())
}

fn set_local_grant(
    api: &mut impl IdentityApi,
    state: &BootstrapState,
    item: Option<&ApiItem>,
) -> Result<()> {
    let grant = format!("/management/v1/users/{}/grants", state.subject);
    if let Some(item) = item {
        update_existing_grant(api, &grant, item)?;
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

fn update_existing_grant(api: &mut impl IdentityApi, grant: &str, item: &ApiItem) -> Result<()> {
    use std::collections::BTreeSet;
    let roles = item
        .role_keys
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    if roles != BTreeSet::from(["localhost"]) {
        api.request(
            &format!("{grant}/{}", item.id),
            &json!({"roleKeys":["localhost"]}),
            "PUT",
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
    let state = provision_state(&mut api, dir, public_url)?;
    let org = local_organization(&mut api)?;
    provision_roles(&mut api, &state)?;
    write_identity_env(dir, issuer, public_url, &state, &org)?;
    report_bootstrap();
    Ok(())
}

fn report_bootstrap() {
    println!("Local ZITADEL project, roles and public PKCE client are provisioned.");
    println!(
        "Credentials remain in the ignored local state directory; no secret values were printed."
    );
}

fn provision_state(
    api: &mut impl IdentityApi,
    dir: &Path,
    public_url: &str,
) -> Result<BootstrapState> {
    let state_path = dir.join("identity-state.json");
    let mut state = load_state(&state_path)?;
    state.project_id = provision_project(api, &state)?;
    save_state(&state_path, &state)?;
    state.subject = provision_subject(api, &state, dir)?;
    save_state(&state_path, &state)?;
    state = provision_client(api, &state, public_url)?;
    save_state(&state_path, &state)?;
    Ok(state)
}

fn local_organization(api: &mut impl IdentityApi) -> Result<String> {
    let org = api
        .request("/management/v1/orgs/me", &Value::Null, "GET")?
        .organization_id;
    ensure!(
        !org.is_empty(),
        "ZITADEL did not identify the local organization"
    );
    Ok(org)
}

fn write_identity_env(
    dir: &Path,
    issuer: &str,
    public_url: &str,
    state: &BootstrapState,
    org: &str,
) -> Result<()> {
    write_private(&dir.join("identity.env"), format!(
        "OIDC_ISSUER_URL={issuer}\nOIDC_CLIENT_ID={}\nOIDC_AUDIENCE={}\nBRIAREUS_NODE_ID=localhost\nOIDC_ROLES_ORGANIZATION_ID={org}\nSERVICE_URL_GATEWAY={public_url}\n",
        state.client_id, state.project_id
    ).as_bytes())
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
        let mut api = existing_public_client();

        assert_eq!(
            provision_client(&mut api, &state, "http://localhost:18080").unwrap(),
            state
        );
        assert!(api.0.is_empty());
    }
    fn existing_public_client() -> Fake {
        Fake(VecDeque::from([(
            "GET".into(),
            "/management/v1/projects/project/apps/old-app".into(),
            ApiReply {
                public_client: true,
                ..Default::default()
            },
        )]))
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
        let mut api = known_grant();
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
    fn known_grant() -> Fake {
        let role = ApiItem {
            name: "localhost".into(),
            ..Default::default()
        };
        let grant = ApiItem {
            id: "grant".into(),
            role_keys: vec!["localhost".into()],
            ..Default::default()
        };
        Fake(VecDeque::from([
            search_reply("/management/v1/projects/project/roles/_search", role),
            search_reply("/management/v1/users/grants/_search", grant),
        ]))
    }

    fn search_reply(path: &str, item: ApiItem) -> (String, String, ApiReply) {
        (
            "POST".into(),
            path.into(),
            ApiReply {
                items: vec![item],
                ..Default::default()
            },
        )
    }

    #[derive(Default)]
    struct Inspect(Option<Value>);

    impl IdentityApi for Inspect {
        fn request(&mut self, _path: &str, body: &Value, method: &str) -> Result<ApiReply> {
            assert_eq!(method, "POST");
            self.0 = Some(body.clone());
            Ok(ApiReply::default())
        }
    }

    #[test]
    fn dynamic_search_keys_use_provider_wire_names_not_static_variable_names() {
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
